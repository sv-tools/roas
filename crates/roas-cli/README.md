# roas-cli

Command-line front-end for [`roas`](https://crates.io/crates/roas): validate and convert OpenAPI specs across versions 2.0 / 3.0.x / 3.1.x / 3.2.x, validate / convert / apply [OpenAPI Overlay](https://spec.openapis.org/overlay/v1.0.0.html) documents (v1.0 / v1.1 / v1.2) via [`roas-overlay`](https://crates.io/crates/roas-overlay), validate / convert [OpenAPI Arazzo](https://spec.openapis.org/arazzo/v1.0.1.html) workflow descriptions (v1.0 / v1.1) via [`roas-arazzo`](https://crates.io/crates/roas-arazzo), and validate / convert [AsyncAPI](https://www.asyncapi.com/docs/reference/specification/v3.1.0) documents (2.6 / 3.0 / 3.1) via [`roas-asyncapi`](https://crates.io/crates/roas-asyncapi).

[![crates.io](https://img.shields.io/crates/v/roas-cli.svg)](https://crates.io/crates/roas-cli)

## Install

The installed binary is named `roas` (the crate is `roas-cli`).

### Cargo

```shell
cargo install roas-cli
```

### Homebrew

```shell
brew install sv-tools/apps/roas
```

The tap is [`sv-tools/homebrew-apps`](https://github.com/sv-tools/homebrew-apps); the formula tracks the latest published release. macOS arm64 and Linux (arm64 / x86_64) only — Intel macOS users should `cargo install` or use Docker.

### Docker

Multi-arch image (`linux/amd64`, `linux/arm64`):

```shell
docker run --rm -v "$PWD:/specs" -w /specs ghcr.io/sv-tools/roas:latest openapi validate openapi.yaml
```

Pinned versions: `ghcr.io/sv-tools/roas:<version>` — see the [GitHub Releases](https://github.com/sv-tools/roas/releases). The image's entrypoint is the `roas` binary, so any subcommand and flags follow `docker run ... ghcr.io/sv-tools/roas:<tag>`.

## Stability

From 1.0 the command-line surface follows semver: the commands, their flags, and
the meaning of exit codes do not change incompatibly without a major bump. A new
subcommand, a new optional flag, or a new value for an existing flag is a minor
release.

Not covered: the wording of diagnostics and reports, which is written for people
and may be reworded in any release, and the versions of the `roas*` libraries the
binary is built against, which are an implementation detail — parse the output
only where a flag documents a machine-readable format.

## Usage

```shell
roas openapi validate [FILE]               # parse + validate an OpenAPI spec
roas openapi convert --to v3_2 [FILE]      # upconvert across versions
roas openapi generate --target rust|go -o DIR [FILE]  # generate Rust or Go types
roas openapi preview [FILE]                # open the spec in a browser via Redoc
roas overlay validate [FILE]               # validate an OpenAPI Overlay document
roas overlay convert --to v1_1 [FILE]      # upconvert an overlay
roas overlay apply --overlay O.yaml [SPEC] # apply overlay(s) to a spec
roas arazzo validate [FILE]                # validate an OpenAPI Arazzo description
roas arazzo check [FILE]                   # located findings, even in broken text, for editors and CI
roas arazzo convert --to v1_1 [FILE]       # upconvert an Arazzo description
roas arazzo list [FILE]                    # what workflows a description offers
roas arazzo run --workflow ID [FILE]       # run one against a real API
roas asyncapi validate [FILE]              # validate an AsyncAPI document
roas asyncapi convert --to v3_1 [FILE]     # upconvert an AsyncAPI document
```

One subcommand group per specification: `openapi` for OpenAPI specs, `overlay` for OpenAPI Overlay documents, `arazzo` for OpenAPI Arazzo workflow descriptions, and `asyncapi` for AsyncAPI documents.

Input can be JSON or YAML. With a file path, the parser is selected by extension (`.yaml` / `.yml` → YAML, everything else → JSON). Pass `-` as the file path, or omit it entirely and pipe the spec, to read from stdin; stdin defaults to JSON. `--format json|yaml` overrides everything.

### Piping specs

Every subcommand accepts the spec on stdin, so they chain naturally. `validate` is silent on stdout by default — pass `--print` to echo the parsed spec downstream:

```shell
cat spec.json | roas openapi validate                    # auto: piped stdin
cat spec.yaml | roas openapi validate --format yaml      # stdin defaults to JSON; override
roas openapi convert --to v3_2 spec.json | roas openapi validate --print | roas openapi preview
```

`openapi preview --watch` requires a real file and is rejected for stdin input.

### `openapi validate`

Auto-detects the spec version from the `openapi` / `swagger` field; pass `--from` to force. External `$ref`s are skipped by default; opt in with `--load`:

```shell
roas openapi validate spec.yaml                   # local refs only
roas openapi validate --load file spec.yaml       # follow `file://` $refs
roas openapi validate --load http spec.yaml       # follow `http(s)://` $refs
roas openapi validate --load file --load http spec.yaml  # both
```

`--ignore <CHECK>` skips a specific validation check; repeat the flag to skip more than one. The list is sourced from `roas::validation::Options` (via roas's `clap` feature), so it stays in sync with the library:

```
missing-tags, external-references, invalid-urls, non-uniq-operation-ids,
unused-path-items, unused-tags, unused-schemas, unused-parameters,
unused-responses, unused-server-variables, unused-examples,
unused-request-bodies, unused-headers, unused-security-schemes,
unused-links, unused-callbacks, unused-media-types,
empty-info-title, empty-info-version, empty-response-description,
empty-external-documentation-url, unknown-fields
```

Run `roas openapi validate --help` for descriptions of each check.

Pass `--print` to echo the parsed spec on stdout (diagnostics stay on stderr), so `validate` can sit in the middle of a pipeline. The output format matches the input: YAML in → YAML out, JSON in → JSON out.

### `openapi convert`

Upconverts a spec to a target version by chaining the existing `TryFrom<v_X::Spec> for v_Y::Spec` migrations. Downconversion is not supported.

```shell
roas openapi convert --to v3_2 spec.json                          # JSON in → JSON out
roas openapi convert --to v3_2 spec.yaml                          # YAML in → YAML out
roas openapi convert --to v3_2 --output-format yaml spec.json     # switch format
roas openapi convert --to v3_1 --from v2 spec.yaml
```

Output goes to stdout. The format matches the input by default (YAML in → YAML out, JSON in → JSON out); pass `--output-format json|yaml` to override.

`--merge <FILE>` (repeatable) layers additional specs on top after conversion. Each merge source uses extension-based format detection (`.yaml`/`.yml` → YAML, otherwise JSON), auto-detects its own OpenAPI version, upconverts to the target version, then merges in incoming-order via `roas::merge`. The merge runs *after* the version conversion and *before* `--apply` / `--collapse`. By default the merge is incoming-wins on scalar conflicts, base keeps its `info` / `openapi`, refs replace silently, and schemas are leaf-replaced. `--merge-option` (repeatable) tunes that:

```shell
roas openapi convert --to v3_2 --merge errors.yaml --merge auth.yaml base.json
roas openapi convert --to v3_2 --merge layer.yaml --merge-option base-wins spec.json
roas openapi convert --to v3_2 --merge layer.yaml --merge-option error-on-conflict spec.json
roas openapi convert --to v3_2 --merge layer.yaml --merge-option deep-merge-object-schemas spec.json
roas openapi convert --to v3_2 --merge layer.yaml --merge-option merge-info spec.json
```

Supported `--merge-option` values: `base-wins`, `error-on-conflict`, `deep-merge-object-schemas`, `merge-info`, `replace-lists-when-empty`. Under `error-on-conflict` the first real collision aborts the merge and `roas` exits non-zero with the conflicting path; the base spec is untouched on error.

`--apply <FILE>` (repeatable) applies OpenAPI Overlay documents to the converted spec. Each overlay is loaded with extension-based format detection, its version detected from the `overlay` field, and applied via [`roas-overlay`](https://crates.io/crates/roas-overlay). The full convert pipeline is **convert → `--merge` → `--apply` → `--collapse`** — overlays apply before collapse so overlay-introduced inline components are lifted into `$ref`s too. (When `--apply` and `--collapse` are combined, the overlaid spec is re-parsed at the target version before collapsing, so it must still be a valid OpenAPI document.) `--apply-option` (repeatable) tunes the apply (`error-on-zero-match`, `error-on-mixed-kind-match`):

```shell
roas openapi convert --to v3_2 --apply patch.yaml spec.json
roas openapi convert --to v3_2 --merge layer.yaml --apply patch.yaml --collapse spec.json
roas openapi convert --to v3_2 --apply patch.yaml --apply-option error-on-zero-match spec.json
```

`--collapse` lifts inline components into the root component bags (`components.*` on v3.x, `definitions` / `parameters` / `responses` on v2) and replaces call sites with `$ref`s, deduplicating structurally identical components. Pass `--load file` and/or `--load http` alongside `--collapse` to also resolve external `$ref`s during collapse.

### `openapi generate`

Generates Rust or Go types from a description of any version, using [`roas-codegen`](https://crates.io/crates/roas-codegen). The description is validated first, with external references skipped and reported. Numbers are read as `f64` by default; a build with the `exact-numbers` feature (`cargo install roas-cli --features exact-numbers`) keeps JSON numbers without rounding them through `f64`. That feature is off by default because it changes how the other commands compare numbers. With it, `exact_numbers = true` in the configuration holds every `number` in the generated types as an exact `Decimal` rather than a float; it needs a JSON description. Two limits remain with it, both upstream: YAML still reads an integer past the 64-bit range, and any decimal, through an `f64`; and an integer between 2^64 and 2^128 inside an object that carries `x-` extensions is refused (`invalid type: integer … as u128`), because the CLI reads every document into a `serde_json::Value` first and serde cannot buffer a 128-bit integer there.

```shell
roas openapi generate --target rust --out src/api spec.yaml       # write src/api/spec.rs
roas openapi generate --target go --out api spec.yaml             # write api/spec.go
roas openapi generate --config codegen.toml --out src/api spec.yaml
roas openapi generate --target rust --out src/api --check spec.yaml  # CI: fail if out of date
```

The generated module is named after `--label`, which defaults to the input file's name: `petstore.yaml` becomes `petstore.rs` or `petstore.go`, and `rust.module` or `go.file` in the configuration overrides it. With `layout = "file_per_type"` in the configuration, each type gets a file of its own: under a `petstore/` directory beside `petstore.rs`, or beside `petstore.go`. A Go file name that `go build` would read as a build constraint, such as `api_linux.go` or `api_test.go`, gets a `_types` suffix instead. Generating Go needs `gofmt`, and the generated Go needs Go 1.27 or later (it uses `encoding/json/v2`); the Go package is `api` unless `go.package` says otherwise. Files are written under a manifest in the output directory, named after the label and the language. Only files the manifest owns are changed or removed, so generated code can sit beside hand-written modules, and several descriptions can share one directory. An existing file no manifest owns is refused unless `--force` is passed or it already holds exactly the generated content, in which case it is adopted and later removed like any other generated file once no longer generated. The output directory must not be a symbolic link, and nothing below it is written through one. The generated header names the input file, not its location, and `rustfmt` runs with an empty configuration, so `--check` gives the same answer in every checkout with the same `roas` version, `exact-numbers` setting and `rustfmt` or `gofmt` version; without `rustfmt`, `--check` refuses to compare Rust output, and Go cannot be generated without `gofmt`. A run holds a lock on `.roas-codegen.lock` in the output directory, and a shared one in any enclosing or nested output directory it reaches. The lock files stay (they mark output directories), are safe to delete when no run is active, and belong in `.gitignore`; the `.roas-codegen-<label>-<language>.json` manifests are committed with the generated files, or `--check` in a fresh checkout reports them out of date. The container image ships without `rustfmt` and `gofmt`, so run `generate` and `--check` where the Rust or Go toolchain is installed. Two descriptions need different labels: reusing a label for a different file is refused. Go is stricter: a directory is one Go package, so each description's Go output needs a directory of its own. A description read from stdin or a pipe (such as `<(curl ...)`) has no recorded path, so it skips that check. After moving a description or the output directory, pass `--replace-source` once to let it keep its label. Renaming one also changes the default label: pass `--label` with the old name together with `--replace-source`, or delete the old manifest and the files it lists.

Diagnostics go to stderr. An error suppresses the affected types; by default it also leaves the output directory untouched, and `--allow-partial` writes what could be generated but still exits with an error. `--strict` treats every warning as an error. Validation checks that say nothing about the generated types, such as unused components or undeclared tags, are skipped by default. `--validate` also generates a `validate()` on every type, checking the constraints its type cannot express. `--allow-codegen-extensions` applies `x-rust-attrs` from the description, which is otherwise ignored because a description is often written by someone else. `--ignore` skips `roas` validation checks as in `openapi validate`.

`--template-dir DIR` renders through your own templates, which override the built-in ones by name (see the [`roas-codegen` README](https://crates.io/crates/roas-codegen) for the contract); the directory holds a `roas-templates.toml` with `template_api = 1`. `--print-context` prints the JSON the templates receive and writes nothing, and `--dump-rendered DIR` also writes the rendered text before the syntax check and the formatter into an existing directory apart from the output directory, for when a template produces code that does not parse. `--dump-scaffold DIR` generates nothing and instead writes, into an existing directory apart from the output directory, a template directory to start from: every built-in template the target, layout and `--validate` render, at its override path, extending the built-in with each of its blocks listed, so it changes nothing until edited.

`--config` takes the TOML file described in the [`roas-codegen` README](https://crates.io/crates/roas-codegen): type substitutions, renames, extra attributes, a header. Flags override it.

`--apply <FILE>` (repeatable) applies OpenAPI Overlay documents to the description as written, at its own OpenAPI version and before it is validated (unlike `openapi convert --apply`, which applies to the converted spec), so a description you do not own can be tailored for generation: a `format` a substitution keys on, an `x-rust-attrs` (with `--allow-codegen-extensions`). Overlays apply in order, and `--apply-option` takes `error-on-zero-match` and `error-on-mixed-kind-match`. Under `exact_numbers` the overlays must be JSON too, as the description must. An Overlay 1.2 overlay whose `extends` names another document is a warning, which `--strict` makes an error. Everything downstream sees the overlaid description: validation, `--print-context`, `--dump-rendered`, the generated files and `--check`, so pass the same overlays to `--check` as to the run that wrote the output. The manifest still records the description, not the overlays, as the label's source.

```shell
roas openapi generate --target rust --out src/api --apply formats.yaml spec.yaml
```

```yaml
overlay: 1.0.0
info: {title: formats, version: "1"}
actions:
  - target: $.components.schemas.Pet.properties.id
    update: {format: uuid}
```

### `overlay`

Work with [OpenAPI Overlay](https://spec.openapis.org/overlay/v1.0.0.html) documents (v1.0, v1.1 and v1.2). The overlay version is auto-detected from the `overlay` field.

```shell
roas overlay validate overlay.yaml                          # parse + validate
roas overlay convert --to v1_1 overlay.json                 # upconvert v1.0 → v1.1
roas overlay apply --overlay patch.yaml spec.json           # apply to a spec
cat spec.json | roas overlay apply --overlay patch.yaml     # spec on stdin
roas overlay apply --overlay a.yaml --overlay b.yaml spec.json | roas openapi validate
```

- **`overlay validate`** — checks structure: the `overlay` version, non-empty `actions`, valid RFC 9535 JSONPath in every `target` (and `copy`), and the mutual-exclusivity rules. `--ignore <CHECK>` skips a check (`empty-info-title`, `empty-info-version`, `unknown-fields`); `--print` echoes the parsed overlay.
- **`overlay convert --to <v1_0|v1_1|v1_2>`** — upconverts an overlay. Only upconversion is supported (v1.0 → v1.1 adds the `copy` action and `info.description`; v1.1 → v1.2 adds reusable actions, `$self` and primitive targets); downconversion errors.
- **`overlay apply`** — applies overlay(s) to a target spec. The spec is the positional argument (or stdin); `--overlay <FILE>` (repeatable, at least one required) names the overlay(s), applied in order. The spec is treated as untyped JSON, so this works for any OpenAPI version. `--apply-option` (repeatable) accepts `error-on-zero-match` and `error-on-mixed-kind-match`. On any apply error the spec is left untouched and `roas` exits non-zero. For an Overlay 1.2 overlay with `extends`, `extends` is resolved against the overlay's `$self` (or its path) and compared with the spec's `$self` and path; a mismatch is a warning on stderr, or an error with `--strict`. A spec piped on stdin is checked only when it has an absolute `$self`.

### `arazzo`

Work with [OpenAPI Arazzo](https://spec.openapis.org/arazzo/v1.0.1.html) workflow descriptions (v1.0 and v1.1). The Arazzo version is auto-detected from the `arazzo` field. Arazzo *describes* sequences of API calls rather than transforming a spec, so there is no `apply`.

```shell
roas arazzo validate workflow.yaml             # parse + validate
roas arazzo convert --to v1_1 workflow.json    # upconvert v1.0 → v1.1
cat workflow.json | roas arazzo validate       # description on stdin
```

- **`arazzo validate`** — checks structure: required / non-empty fields, source-name and component/output-key patterns, uniqueness of source names / workflow ids / step ids, the step shape rules (OpenAPI / AsyncAPI / Workflow), criterion type / context / version constraints, `goto` action targets, and unknown fields on extensible objects. `--ignore <CHECK>` skips a check (`empty-info-title`, `empty-info-version`, `unknown-fields`); `--print` echoes the parsed description. Findings name the line and column of the field (`#.info.title at line 3, column 10: must not be empty`), and a description that does not fit the model names the field that does not, and where it is (`#.workflows[0].workflowId at line 11, column 17: invalid type: sequence, expected a string`). An unknown field on an extensible object (neither a field of the declared version nor an `x-` extension) fails validation unless `--ignore unknown-fields` is passed; an extra key dropped by a non-extensible Reusable Object is reported as a located warning (`warning: #.workflows[0].steps[0].parameters[0].x-note at line 4, column 3: …`), also suppressed by `--ignore unknown-fields`. `arazzo run` refuses any unknown member unless `--ignore unknown-fields` is passed.
- **`arazzo convert --to <v1_0|v1_1>`** — upconverts a description. Only upconversion is supported (v1.0 → v1.1 adds `$self`, AsyncAPI steps, selectors, expression types, and action `parameters`); downconversion errors.
- **`arazzo list`** — prints each workflow's id, summary, `dependsOn`, inputs (with types, and which are required) and steps. What to pass to `arazzo run --workflow`, and what inputs it wants.

```text
buyPet
  summary: Find then order a pet
  depends on: authenticate
  inputs: petId (string, required), token (string)
  steps: 2 (findPet, orderPet)
```

- **`arazzo check`** — reads a description the way an editor does and prints its findings with their line and column, on stdout. A syntax error is located and reported on its own. Text that parses is checked part by part (`info`, each source, each workflow, `components`), so one part that does not fit the model does not hide another; only once every part fits is the description validated and unknown members reported as warnings, so fixing the first findings can bring out more. The format is detected as for `validate` (the file extension, JSON on stdin) and read as strictly, so a file `validate` refuses is not passed here; `--format json|yaml` overrides it, and `--ignore <CHECK>` works as for `validate`. `--output-format text` (the default) prints one line per finding (`error: #.info.title at line 3, column 10: …`); `json` and `yaml` print a document for tools — linter plugins, CI annotations — with `arazzo` (the version the text declares, or null), `complete` (whether the whole text was read) and `diagnostics`, each with `severity` (`error` or `warning`), `path` (null for a finding about the text itself, such as a syntax error), `message` and `range` (null when the finding cannot be located). A range's `start` and `end` give the one-based `line` and `column` (in characters), `utf16Column` (one-based too: an LSP `character` is one less) and the byte `offset`. It exits non-zero when any finding is an error, never on warnings alone.

- **`arazzo run`** — runs a workflow via [`roas-arazzo-executor`](https://crates.io/crates/roas-arazzo-executor): every step's request, its criteria, its `retry` / `goto` / `end` actions, and the workflows it calls. This is the one command that talks to an API rather than reading a document. What it parses, resolves, validates and runs, what it refuses (AsyncAPI steps, which need a message client the CLI does not have — the library's `execute_with_messages` runs them — and XPath unless the binary is built with the `xpath` feature: `cargo install roas-cli --features xpath`), and how `dependsOn` is scheduled — one at a time, each dependency once, is the executor's [support matrix](https://crates.io/crates/roas-arazzo-executor#support-matrix).

```shell
roas arazzo run buy.arazzo.yaml --load file --input petId=7
roas arazzo run buy.arazzo.yaml --source petStore=./openapi.yaml --base-url petStore=http://127.0.0.1:8080
roas arazzo run buy.arazzo.yaml --workflow buyPet --inputs inputs.yaml --header 'Authorization: Bearer …'
```

```text
workflow `buyPet` succeeded
- findPet GET http://127.0.0.1:8080/pets/7 → 200
- orderPet POST http://127.0.0.1:8080/orders → 201
  orderId = "o-1"
  petName = "fluffy"
```

`--workflow <ID>` says which workflow to run. A description with one workflow needs no flag; with several the command stops and lists them rather than picking, since running the wrong one means real requests against a real API. A workflow's `dependsOn` still pulls in what it needs, in order, and those steps appear in the report under their own workflow.

It needs the source descriptions the steps point at: name them with `--source <name>=<path>`, or let `--load file` / `--load http` fetch them by the URLs the description gives (a relative URL is read from beside the description). `--input name=value` sets one input — read as JSON where it is JSON, so `--input n=7` is a number and `--input n=seven` a string — and `--inputs <FILE>` takes an object of them. `--base-url <name>=<url>` sends a source's requests elsewhere, which is how a workflow written against production runs against a test server. `--max-steps` bounds a `goto` that loops, and `--timeout <MS>` the time the whole run may take, counted once the sources are loaded (no limit by default). `--parallel <N>` lets up to `N` requests be in flight at once — a step runs beside others only when it is an HTTP step with no actions, in a workflow with none, and does not depend on or read a step still in flight — and the workflows the one asked for depends on run together where none can tell which ran first; steps run one at a time by default.

A step may call a workflow of another Arazzo document, `$sourceDescriptions.<name>.<workflowId>`, when `<name>` is an Arazzo source. Supply that document with `--source <name>=<path>` or let `--load` fetch it; its own sources are resolved beside it, fetched with `--load` or preloaded offline with `--source-document <path>`. Its workflows run against its own sources, components and `$self`. `--base-url <name>.<source>=<url>` redirects a source of that document only, for example `--base-url shared.petStore=http://127.0.0.1:8080`; a misspelled name is an error, as is a dotted flag that gives a source a different URL than another flag reaching it (a repeated plain flag keeps its last value, as before), but an override for a document the selected workflow never reaches is ignored, so one set of flags serves every workflow. Steps of external workflows are listed with the document they came from, and a problem preparation finds in an external document is named with that document and the line and column in it.

The description is validated before anything is sent — a run makes real requests, and a description that does not hold together should not make them. `--ignore <CHECK>` lets one pass, as `arazzo validate --ignore` does. A member the model does not know, in the description or in an external Arazzo document it reaches, is an error there, located at its name (unless `--ignore unknown-fields` is passed); spell it as a field, or, where the object allows extensions (all but a Reusable Object do), prefix it with `x-` to keep it as one.

`arazzo run` also validates workflow inputs against JSON Schema 2020-12 by
default. Missing required inputs and wrong types stop before the affected
workflow sends a request, including workflow calls and recovery transfers.
Initial root/dependency inputs are checked before any request. There is no
coercion or default insertion, and `format` is an annotation. For a string
containing digits, use `--input 'petId="7"'`, not `--input petId=7`.

Schemas are compiled during preparation and references resolve only from supplied
documents. Repeat `--schema URI=FILE` to supply external resources under their
declared retrieval URIs, e.g. `--schema https://example.com/input.json=./input.json`.
`--source-document FILE` also accepts schema documents (using the file retrieval
URI and schema `$id`). `$id`, `$anchor`, relative references and reusable Arazzo
inputs are supported; `--load http`/`--load file` never implicitly fetch schema
references. `--skip-input-validation` explicitly restores pass-through behavior
and prints a warning unless `--quiet` is set. `arazzo validate` still checks model
structure, not runtime input conformance. See the
[executor profile](../roas-arazzo-executor/README.md#workflow-input-validation)
for reference-catalog checks, diagnostics and limits.

Source loading uses document-local aliases and Arazzo `$self` identities. Relative
references use `$self` when present, otherwise the retrieval location; a relative
`$self` first resolves against that location. HTTP redirects retain the final URL.
`--source <name>=<path>` is an explicit root-alias override. Repeat
`--source-document <FILE>` to preload additional possible documents by identity
before any links are resolved, without assigning a root alias. This also accepts
complete standalone Path Item reference resources without an OpenAPI version.

By default only sources needed by the selected workflow (plus explicit `--source`
entries) are traversed. `--load-all-sources` traverses all root sources and linked
Arazzo documents; it does **not** grant file/network access without `--load`.
`--source-max-documents` (default 256) bounds existing supplied documents plus
distinct loader attempts, including failures. `--source-max-depth` (default 32)
bounds graph expansion, independently of `--max-steps`. Cycles and shared sources
reuse document handles. These are not byte-size limits or a network sandbox;
only enable `--load http` for documents whose referenced destinations you trust.

Selected OpenAPI sources load their reachable Path Item `$ref` chains under the
same `--load` policy and budgets; schema, parameter, response and callback references
are not fetched. Local references and preloaded reference files need no fetcher.
Missing targets, cycles, overlapping Path Item fields and duplicate operation IDs
prevent checked execution when they affect a needed source. Loading diagnostics
identify the referring document and JSON Pointer.

Relative API servers use the retrieval URL of the document containing the selected
Server Object, including redirects. OpenAPI 3.2 `$self` controls reference identity,
not the endpoint origin. Operation/Path Item/root server precedence, variable defaults
and absolute `--base-url` overrides are supported. For a file-based API without an
absolute server, supply `--base-url`; a file URL is not an HTTP endpoint. See the
[executor's operation profile](../roas-arazzo-executor/README.md#openapi-operation-resolution)
for version-specific methods, pointer syntax and compatibility policies.

An unavailable unrelated source is a located warning, not necessarily a failed run.
Checked preparation still rejects missing required sources and an unprovable bare
operation ID before sending API requests. Canonical `$self` identities are used by
default; `--allow-source-retrieval-aliases` explicitly permits noncanonical Arazzo
retrieval URLs as a compatibility extension. Loading linked AsyncAPI documents
does not add broker execution.

The report goes to **stderr** and the workflow's outputs to **stdout**, so the outputs pipe onward; `--quiet` silences the report. The exit status follows the workflow: non-zero when it failed.

### `asyncapi`

Work with [AsyncAPI](https://www.asyncapi.com/docs/reference/specification/v3.1.0) documents (2.6, 3.0 and 3.1). The version is auto-detected from the `asyncapi` field. AsyncAPI describes an event-driven API rather than transforming a spec, so there is no `apply`.

```shell
roas asyncapi validate events.yaml                               # parse + validate
roas asyncapi convert --to v3_0 events26.yaml                    # upconvert 2.6 → 3.0
roas asyncapi convert --to v3_1 --strict e.json                  # fail if anything is lost
roas asyncapi generate --target rust --out src/gen events.yaml   # generate Rust types
roas asyncapi generate --target rust --envelopes --out src/gen events.yaml
roas asyncapi generate --target go --validate --check --out gen events.yaml
cat events.json | roas asyncapi validate                         # document on stdin
```

- **`asyncapi validate`** — checks structure and cross-references: required / non-empty fields, unknown non-`x-` fields, server and channel wiring, operation and reply targets, message and schema references (every `$ref` is followed to what it names, and judged against the kind of object that position holds), and channel parameters against the address. `--check <CHECK>` adjusts one check — `empty-info-title`, `empty-info-version`, `unused-channel-parameter`, and `unknown-fields` relax one, `external-reference` adds one, requiring the document to be self-contained. `--print` echoes the parsed document.
- **`asyncapi convert --to <v2_6|v3_0|v3_1>`** — upconverts a document; downconversion errors. 3.0 → 3.1 is the object model unchanged. **2.6 → 3.x is lossy**: v3 keys a channel by name and carries the address inside it, moves operations to a map of their own and states them from the application's point of view (`publish` → `receive`, `subscribe` → `send`), and gives a parameter no schema. The conversion invents the names v3 needs and reports every one of them, along with everything it could not carry, to stderr — stdout is the document alone, so a pipeline is unaffected. `--strict` turns any such note into a failure (nothing is written to stdout), and `--quiet` silences the report.
- **`asyncapi generate --out <DIR> --target <rust|go>`** — generates Rust or Go types from AsyncAPI 2.6, 3.0, or 3.1 descriptions (`components.schemas` plus inline message `payload` and `headers` schemas, with `Message.traits` applied). Pass `--envelopes` (or set `[asyncapi] envelopes = true` in config) to also emit pure in-memory message envelopes, channel message enums, and channel address/parameter helpers. Supports the same configuration, validation (`--validate`), manifest ownership, `--check`, `--strict`, `--allow-partial`, `--template-dir`, `--print-context`, `--dump-rendered`, and `--dump-scaffold` workflow as `openapi generate`. `--ignore <OPTION>` relaxes an AsyncAPI validation check before generating.

### `openapi preview`

Starts a local HTTP server on `127.0.0.1:<random>` that serves the spec, embedded inside an HTML page rendered with either [Redoc](https://redocly.com/redoc) (default) or [Swagger UI](https://swagger.io/tools/swagger-ui/), and opens the default browser pointed at it. Pass `--no-open` to skip the browser launch (the URL is printed to stderr in either case). Ctrl+C tears the server down.

```shell
roas openapi preview spec.yaml                               # Redoc (default)
roas openapi preview --renderer swagger-ui spec.yaml         # Swagger UI
roas openapi preview --watch spec.yaml                       # live-reload on file change
roas openapi preview --no-open --from v3_1 spec.json
```

`--watch` watches the spec file and pushes a Server-Sent-Events reload to the browser on every change; the page reloads itself and re-fetches `/spec`. If a write produces a parse error the previous good JSON is kept and the error is logged to stderr. `--watch` requires a real file — stdin input is rejected. Both renderers target OpenAPI 3.0 / 3.1 today — v3.2-specific fields are skipped silently. To preview an older spec under a v3.0+ renderer, upconvert it once with `roas openapi convert --to v3_1 spec.json` and serve the result.

### `completions`

Prints a shell completion script to stdout. Supported shells: `bash`, `zsh`, `fish`, `powershell`, `elvish`. Pipe the output into the location your shell expects:

```shell
roas completions bash       > /etc/bash_completion.d/roas
roas completions zsh        > "${fpath[1]}/_roas"
roas completions fish       > ~/.config/fish/completions/roas.fish
```

The Homebrew formula auto-installs completions for bash/zsh/fish; the Docker image carries the same `completions` subcommand if you need to extract scripts in containerised builds.

### `manpages`

Generates troff manpages — top-level `roas.1`, one per group (`roas-openapi.1`, `roas-arazzo.1`, …) and one per command inside a group (`roas-openapi-validate.1`, `roas-arazzo-run.1`, …) — into an output directory:

```shell
roas manpages --out /tmp/man
man /tmp/man/roas-openapi-validate.1
```

For a system-wide install: `roas manpages --out "$(brew --prefix)/share/man/man1"` (Homebrew), or `roas manpages --out ~/.local/share/man/man1` for a per-user install. The Homebrew formula installs these automatically.

## License

Licensed under either of [Apache License, Version 2.0](../../LICENSE-APACHE) or [MIT license](../../LICENSE-MIT) at your option.
