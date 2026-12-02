use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("roas-cli-e2e-{tag}-{}-{n}", std::process::id(),));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).expect("write fixture");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_roas(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_roas"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn roas")
}

fn run_roas_stdin(args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_roas"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn roas");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for roas")
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("UTF-8 stderr")
}

fn have_rustfmt() -> bool {
    Command::new("rustfmt")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn openapi_validate_covers_valid_invalid_ignore_and_yaml_stdin() {
    let dir = TempDir::new("openapi-validate");

    // Valid OpenAPI 3.1 document.
    let valid = dir.write(
        "valid.json",
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "Petstore", "version": "1.0.0" },
            "paths": {}
        })
        .to_string(),
    );
    let out = run_roas(&["openapi", "validate", valid.to_str().unwrap()]);
    let err = stderr_str(&out);
    assert!(out.status.success(), "expected exit 0, stderr: {err}");
    assert!(err.contains("valid OpenAPI 3.1"), "stderr: {err}");

    // Spec with an undeclared tag fails validation unless `--ignore missing-tags` is passed.
    let missing_tag = dir.write(
        "missing-tag.json",
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "Petstore", "version": "1.0.0" },
            "paths": {
                "/pets": {
                    "get": {
                        "tags": ["pets"],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        })
        .to_string(),
    );
    let out = run_roas(&["openapi", "validate", missing_tag.to_str().unwrap()]);
    let err = stderr_str(&out);
    assert!(!out.status.success(), "undeclared tag must fail validation");
    assert!(err.contains("validation failed"), "stderr: {err}");

    let out = run_roas(&[
        "openapi",
        "validate",
        "--ignore",
        "missing-tags",
        missing_tag.to_str().unwrap(),
    ]);
    let err = stderr_str(&out);
    assert!(
        out.status.success(),
        "--ignore missing-tags must pass, stderr: {err}"
    );
    assert!(err.contains("valid OpenAPI 3.1"), "stderr: {err}");

    // YAML spec piped on stdin with `--format yaml`.
    let yaml_spec = "openapi: '3.1.0'\ninfo:\n  title: Piped\n  version: '1.0.0'\npaths: {}\n";
    let out = run_roas_stdin(&["openapi", "validate", "--format", "yaml"], yaml_spec);
    let err = stderr_str(&out);
    assert!(out.status.success(), "piped YAML must pass, stderr: {err}");
    assert!(err.contains("<stdin>"), "stderr: {err}");
    assert!(err.contains("valid OpenAPI 3.1"), "stderr: {err}");
}

#[test]
fn openapi_convert_upconverts_v3_0_to_v3_2_and_applies_overlay() {
    let dir = TempDir::new("openapi-convert");

    let spec_v3_0 = dir.write(
        "petstore-3.0.json",
        &json!({
            "openapi": "3.0.3",
            "info": { "title": "Petstore", "version": "1.0.0" },
            "paths": {
                "/pets": {
                    "get": {
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        })
        .to_string(),
    );
    let out = run_roas(&[
        "openapi",
        "convert",
        "--to",
        "v3_2",
        spec_v3_0.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "convert failed, stderr: {}",
        stderr_str(&out)
    );
    let converted: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(converted["openapi"], "3.2.0");
    assert_eq!(converted["info"]["title"], "Petstore");

    let overlay = dir.write(
        "desc-overlay.json",
        &json!({
            "overlay": "1.0.0",
            "info": { "title": "Add description", "version": "1.0.0" },
            "actions": [
                {
                    "target": "$.info",
                    "update": { "description": "Added via overlay" }
                }
            ]
        })
        .to_string(),
    );
    let out = run_roas(&[
        "openapi",
        "convert",
        "--to",
        "v3_2",
        "--apply",
        overlay.to_str().unwrap(),
        spec_v3_0.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "convert --apply failed, stderr: {}",
        stderr_str(&out)
    );
    let overlaid: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(overlaid["openapi"], "3.2.0");
    assert_eq!(overlaid["info"]["description"], "Added via overlay");
}

#[test]
fn openapi_generate_writes_rust_and_checks_clean_and_drift() {
    let dir = TempDir::new("openapi-generate");
    let spec = dir.write(
        "pets.json",
        &json!({
            "openapi": "3.2.0",
            "info": { "title": "Pets", "version": "1.0.0" },
            "paths": {},
            "components": {
                "schemas": {
                    "Pet": {
                        "type": "object",
                        "required": ["name"],
                        "properties": {
                            "name": { "type": "string" }
                        }
                    }
                }
            }
        })
        .to_string(),
    );
    let out_dir = dir.path().join("gen");

    let out = run_roas(&[
        "openapi",
        "generate",
        "--target",
        "rust",
        "--ignore",
        "unused-schemas",
        "--out",
        out_dir.to_str().unwrap(),
        spec.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "generate failed, stderr: {}",
        stderr_str(&out)
    );
    let generated_file = out_dir.join("pets.rs");
    let code = fs::read_to_string(&generated_file).expect("read generated pets.rs");
    assert!(code.contains("pub struct Pet {"), "code:\n{code}");

    if !have_rustfmt() {
        return;
    }

    // `--check` exits 0 when files are up to date.
    let out = run_roas(&[
        "openapi",
        "generate",
        "--target",
        "rust",
        "--ignore",
        "unused-schemas",
        "--out",
        out_dir.to_str().unwrap(),
        "--check",
        spec.to_str().unwrap(),
    ]);
    let err = stderr_str(&out);
    assert!(
        out.status.success(),
        "--check on clean output must succeed, stderr: {err}"
    );
    assert!(err.contains("up to date"), "stderr: {err}");

    // Introducing drift causes `--check` to exit non-zero.
    fs::write(&generated_file, format!("{code}\n// manual drift\n")).expect("write drift");
    let out = run_roas(&[
        "openapi",
        "generate",
        "--target",
        "rust",
        "--ignore",
        "unused-schemas",
        "--out",
        out_dir.to_str().unwrap(),
        "--check",
        spec.to_str().unwrap(),
    ]);
    let err = stderr_str(&out);
    assert!(
        !out.status.success(),
        "--check on drifted output must fail, stderr: {err}"
    );
    assert!(err.contains("out of date"), "stderr: {err}");
}

#[test]
fn overlay_validate_convert_and_apply_work_end_to_end() {
    let dir = TempDir::new("overlay");

    let overlay_v1_0 = dir.write(
        "overlay.json",
        &json!({
            "overlay": "1.0.0",
            "info": { "title": "Describe API", "version": "1.0.0" },
            "actions": [
                {
                    "target": "$.info",
                    "update": { "description": "Updated by overlay" }
                }
            ]
        })
        .to_string(),
    );
    let out = run_roas(&["overlay", "validate", overlay_v1_0.to_str().unwrap()]);
    let err = stderr_str(&out);
    assert!(
        out.status.success(),
        "overlay validate failed, stderr: {err}"
    );
    assert!(err.contains("valid Overlay 1.0"), "stderr: {err}");

    let bad_overlay = dir.write(
        "bad-overlay.json",
        &json!({
            "overlay": "1.0.0",
            "info": { "title": "Empty", "version": "1.0.0" },
            "actions": []
        })
        .to_string(),
    );
    let out = run_roas(&["overlay", "validate", bad_overlay.to_str().unwrap()]);
    assert!(
        !out.status.success(),
        "empty actions overlay must fail validation"
    );

    let out = run_roas(&[
        "overlay",
        "convert",
        "--to",
        "v1_1",
        overlay_v1_0.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "overlay convert failed, stderr: {}",
        stderr_str(&out)
    );
    let converted: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(converted["overlay"], "1.1.0");

    let spec = dir.write(
        "spec.json",
        &json!({
            "openapi": "3.1.0",
            "info": { "title": "API", "version": "1.0.0" },
            "paths": {}
        })
        .to_string(),
    );
    let out = run_roas(&[
        "overlay",
        "apply",
        "--overlay",
        overlay_v1_0.to_str().unwrap(),
        spec.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "overlay apply failed, stderr: {}",
        stderr_str(&out)
    );
    let applied: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(applied["info"]["description"], "Updated by overlay");
}

#[test]
fn arazzo_validate_check_convert_and_list_work_end_to_end() {
    let dir = TempDir::new("arazzo");

    let arazzo_v1_0 = dir.write(
        "workflow.json",
        &json!({
            "arazzo": "1.0.1",
            "info": { "title": "Pet Workflows", "version": "1.0.0" },
            "sourceDescriptions": [
                {
                    "name": "petstore",
                    "url": "https://example.test/petstore.json",
                    "type": "openapi"
                }
            ],
            "workflows": [
                {
                    "workflowId": "listPets",
                    "summary": "List available pets",
                    "steps": [
                        {
                            "stepId": "getPets",
                            "operationId": "getPets"
                        }
                    ]
                }
            ]
        })
        .to_string(),
    );

    // `arazzo validate`
    let out = run_roas(&["arazzo", "validate", arazzo_v1_0.to_str().unwrap()]);
    let err = stderr_str(&out);
    assert!(out.status.success(), "arazzo validate failed: {err}");
    assert!(err.contains("valid Arazzo 1.0"), "stderr: {err}");

    let invalid_arazzo = dir.write(
        "invalid.json",
        &json!({
            "arazzo": "1.0.1",
            "info": { "title": "Empty", "version": "1.0.0" },
            "sourceDescriptions": [],
            "workflows": []
        })
        .to_string(),
    );
    let out = run_roas(&["arazzo", "validate", invalid_arazzo.to_str().unwrap()]);
    assert!(!out.status.success(), "invalid arazzo must fail validate");

    // `arazzo check` (clean text, clean json, and invalid document)
    let out = run_roas(&["arazzo", "check", arazzo_v1_0.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "arazzo check failed: {}",
        stderr_str(&out)
    );

    let out = run_roas(&[
        "arazzo",
        "check",
        "--output-format",
        "json",
        arazzo_v1_0.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "arazzo check --output-format json failed: {}",
        stderr_str(&out)
    );
    let report: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON check output");
    assert!(report.is_object() || report.is_array(), "{report}");

    let out = run_roas(&["arazzo", "check", invalid_arazzo.to_str().unwrap()]);
    assert!(!out.status.success(), "invalid arazzo must fail check");

    // `arazzo convert` (v1.0 -> v1.1)
    let out = run_roas(&[
        "arazzo",
        "convert",
        "--to",
        "v1_1",
        arazzo_v1_0.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "arazzo convert failed: {}",
        stderr_str(&out)
    );
    let converted: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(converted["arazzo"], "1.1.0");

    // `arazzo list`
    let out = run_roas(&["arazzo", "list", arazzo_v1_0.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "arazzo list failed: {}",
        stderr_str(&out)
    );
    let listed = stdout_str(&out);
    assert!(listed.contains("listPets"), "stdout: {listed}");
}

#[test]
fn asyncapi_validate_and_convert_work_end_to_end() {
    let dir = TempDir::new("asyncapi");

    let doc_v2_6 = dir.write(
        "events.json",
        &json!({
            "asyncapi": "2.6.0",
            "info": { "title": "Events", "version": "1.0.0" },
            "channels": {
                "user/signedup": {
                    "publish": {
                        "operationId": "onUserSignedUp",
                        "message": {
                            "payload": { "type": "object" }
                        }
                    }
                }
            }
        })
        .to_string(),
    );

    let out = run_roas(&["asyncapi", "validate", doc_v2_6.to_str().unwrap()]);
    let err = stderr_str(&out);
    assert!(out.status.success(), "asyncapi validate failed: {err}");
    assert!(err.contains("valid AsyncAPI 2.6"), "stderr: {err}");

    let invalid = dir.write(
        "bad-events.json",
        &json!({
            "asyncapi": "2.6.0",
            "info": { "title": "", "version": "" },
            "channels": {}
        })
        .to_string(),
    );
    let out = run_roas(&["asyncapi", "validate", invalid.to_str().unwrap()]);
    assert!(!out.status.success(), "invalid asyncapi must fail");

    let out = run_roas(&[
        "asyncapi",
        "convert",
        "--to",
        "v3_0",
        doc_v2_6.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi convert failed: {}",
        stderr_str(&out)
    );
    let converted: Value = serde_json::from_str(&stdout_str(&out)).expect("valid JSON stdout");
    assert_eq!(converted["asyncapi"], "3.0.0");

    // `asyncapi generate` (Rust + Go + --validate + --check clean & drift)
    let doc_v3_1 = dir.write(
        "streetlights.json",
        &json!({
            "asyncapi": "3.1.0",
            "info": { "title": "Streetlights", "version": "1.0.0" },
            "channels": {
                "lightMeasured": {
                    "address": "lighting/measured",
                    "messages": {
                        "lightMeasured": {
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
            },
            "components": {
                "schemas": {
                    "Measurement": {
                        "type": "object",
                        "required": ["lumens"],
                        "properties": {
                            "lumens": { "type": "integer", "format": "int32", "minimum": 0 }
                        }
                    }
                }
            }
        })
        .to_string(),
    );

    let out_rs = dir.path().join("gen-rs");
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--validate",
        "--out",
        out_rs.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate rust failed: {}",
        stderr_str(&out)
    );
    let generated_rs = fs::read_to_string(out_rs.join("streetlights.rs")).expect("streetlights.rs");
    assert!(
        generated_rs.contains("pub struct Measurement"),
        "{generated_rs}"
    );
    assert!(
        generated_rs.contains("pub struct LightMeasuredHeaders"),
        "{generated_rs}"
    );
    assert!(
        !generated_rs.contains("LightMeasuredMessage"),
        "envelopes must be opt-in: {generated_rs}"
    );

    // `--envelopes` emits message envelopes, channel enums, and address helpers.
    let out_env = dir.path().join("gen-env");
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--validate",
        "--envelopes",
        "--out",
        out_env.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate --envelopes failed: {}",
        stderr_str(&out)
    );
    let env_rs = fs::read_to_string(out_env.join("streetlights.rs")).expect("streetlights.rs");
    assert!(
        env_rs.contains("pub struct LightMeasuredMessage"),
        "{env_rs}"
    );
    assert!(
        env_rs.contains("pub enum LightMeasuredChannelMessage"),
        "{env_rs}"
    );
    assert!(
        env_rs.contains("pub const ADDRESS: &'static str = \"lighting/measured\""),
        "{env_rs}"
    );

    // `--check` succeeds while up to date
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--validate",
        "--check",
        "--out",
        out_rs.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate --check (clean) failed: {}",
        stderr_str(&out)
    );

    // `--check` fails on drift
    fs::write(out_rs.join("streetlights.rs"), "// drifted\n").expect("drift file");
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--validate",
        "--check",
        "--out",
        out_rs.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "asyncapi generate --check must fail on drift"
    );

    // `--print-context` prints JSON to stdout
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--print-context",
        "--out",
        out_rs.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate --print-context failed: {}",
        stderr_str(&out)
    );
    assert!(stdout_str(&out).contains("Measurement"));

    // `--dump-rendered` writes rendered files into a separate directory
    let rendered_dir = dir.path().join("rendered");
    fs::create_dir_all(&rendered_dir).expect("mkdir rendered");
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--dump-rendered",
        rendered_dir.to_str().unwrap(),
        "--out",
        out_rs.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate --dump-rendered failed: {}",
        stderr_str(&out)
    );
    assert!(rendered_dir.join("streetlights.rs").exists());

    // `--ignore unknown-fields` lets a doc with an unknown top-level key generate
    let with_unknown = dir.write(
        "unknown.json",
        &json!({
            "asyncapi": "3.1.0",
            "info": { "title": "U", "version": "1.0.0" },
            "extraKey": true,
            "components": {
                "schemas": {
                    "Item": { "type": "object", "properties": { "id": { "type": "string" } } }
                }
            }
        })
        .to_string(),
    );
    let out_unk = dir.path().join("gen-unk");
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--out",
        out_unk.to_str().unwrap(),
        with_unknown.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "unknown key must fail without --ignore"
    );
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--ignore",
        "unknown-fields",
        "--out",
        out_unk.to_str().unwrap(),
        with_unknown.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "asyncapi generate --ignore unknown-fields failed: {}",
        stderr_str(&out)
    );

    // Invalid `--label` fails cleanly
    let out = run_roas(&[
        "asyncapi",
        "generate",
        "--target",
        "rust",
        "--label",
        "bad/label",
        "--out",
        out_unk.to_str().unwrap(),
        doc_v3_1.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "invalid label must fail");
}

#[test]
fn completions_zsh_and_manpages_work_end_to_end() {
    let out = run_roas(&["completions", "zsh"]);
    assert!(
        out.status.success(),
        "completions zsh failed: {}",
        stderr_str(&out)
    );
    let script = stdout_str(&out);
    assert!(script.contains("#compdef roas"), "stdout:\n{script}");

    let dir = TempDir::new("manpages");
    let man_dir = dir.path().join("man1");
    let out = run_roas(&["manpages", "--out", man_dir.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "manpages failed: {}",
        stderr_str(&out)
    );
    for page in [
        "roas.1",
        "roas-openapi.1",
        "roas-openapi-validate.1",
        "roas-openapi-convert.1",
        "roas-openapi-generate.1",
        "roas-openapi-preview.1",
        "roas-overlay.1",
        "roas-overlay-apply.1",
        "roas-arazzo.1",
        "roas-arazzo-check.1",
        "roas-arazzo-list.1",
        "roas-asyncapi.1",
        "roas-asyncapi-convert.1",
        "roas-asyncapi-generate.1",
        "roas-completions.1",
        "roas-manpages.1",
    ] {
        let path = man_dir.join(page);
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("expected manpage {}: {e}", path.display()));
        assert!(text.contains(".TH "), "{page} missing troff .TH header");
    }
}
