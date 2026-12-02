//! Generate Rust and Go types from AsyncAPI 2.6 / 3.0 / 3.1 descriptions.
//!
//! Mirrors the OpenAPI pipeline at the crate root: [`AsyncApiDocument::parse`]
//! detects the version and normalizes every description to AsyncAPI 3.1,
//! [`validate`] checks it with `roas-asyncapi`, and [`generate`] turns a
//! [`ValidatedAsyncApiDocument`] plus a [`Config`] into a
//! [`Generation`] using the same lowering, validation,
//! Rust/Go backends, templates, and manifest writer as OpenAPI generation.
//!
//! Types are collected from `components.schemas` as well as inline message
//! `payload` and `headers` schemas on `components.messages` and channel
//! messages (with `Message.traits` applied). When `config.asyncapi.envelopes`
//! is enabled, pure in-memory message envelopes (`<Msg>Message`), channel
//! message enums (`<Channel>ChannelMessage`), and channel address/parameter
//! helpers (`<Channel>Params`, parameter enums, and static address constants)
//! are emitted alongside the schema types.
//!
//! ```no_run
//! use roas_codegen::asyncapi::{
//!     AsyncApiDocument, generate, generation_options, validate,
//! };
//! use roas_codegen::{ConfigFile, Input, Target};
//! use url::Url;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let bytes = std::fs::read("asyncapi.yaml")?;
//! let document = AsyncApiDocument::parse(
//!     Input::Yaml(bytes),
//!     Url::parse("file:///asyncapi.yaml")?,
//! )?;
//! let document = validate(document, generation_options())?;
//! let mut file = ConfigFile::default();
//! file.target = Some(Target::Rust);
//! let config = file.build()?;
//! let generation = generate(&document, &config)?;
//! for file in &generation.files {
//!     println!("{}: {} bytes", file.path.display(), file.contents.len());
//! }
//! # Ok(()) }
//! ```

mod envelopes;
mod front;
mod source;
mod validate;

use crate::config::Config;
use crate::generate::{
    GenerateError, GeneratedFile, Generation, Prepared, TemplateContext, check_config_and_fidelity,
    context_prepared, emit_prepared, prepare_from_front, render_prepared,
};

pub use source::{AsyncApiDocument, AsyncApiSourceError, AsyncApiVersion};
pub use validate::{
    AsyncApiValidationError, ValidatedAsyncApiDocument, generation_options, validate,
};

fn prepare(
    document: &ValidatedAsyncApiDocument,
    config: &Config,
) -> Result<Prepared, GenerateError> {
    check_config_and_fidelity(document.uri(), document.fidelity(), config)?;
    let mut diagnostics = document.diagnostics();
    let translated = front::AsyncApiTranslator {
        uri: document.uri(),
        raw: document.raw(),
        report_lost: config.validation,
        collect_envelopes: config.asyncapi.envelopes,
    }
    .translate(document.spec());
    diagnostics.extend(translated.diagnostics);
    let mut prepared = prepare_from_front(
        &translated.front,
        document.uri(),
        config,
        diagnostics,
        &translated.suppressed,
        |p| p.to_owned(),
        |_| {},
    );
    if config.asyncapi.envelopes
        && let Some(ir) = prepared.ir.as_mut()
    {
        envelopes::attach_envelopes(
            ir,
            &translated.envelopes,
            document.uri(),
            &mut prepared.diagnostics,
        );
    }
    Ok(prepared)
}

/// Generate Rust or Go types from a validated AsyncAPI description.
pub fn generate(
    document: &ValidatedAsyncApiDocument,
    config: &Config,
) -> Result<Generation, GenerateError> {
    let prepared = prepare(document, config)?;
    emit_prepared(prepared, document.uri(), config, |_| {})
}

/// The exact JSON context the templates receive for an AsyncAPI description.
/// What `roas asyncapi generate --print-context` prints.
pub fn template_context(
    document: &ValidatedAsyncApiDocument,
    config: &Config,
) -> Result<TemplateContext, GenerateError> {
    let prepared = prepare(document, config)?;
    context_prepared(prepared, config, |_| {})
}

/// The files as the templates render them, before syntax checking and
/// formatting: what `roas asyncapi generate --dump-rendered` writes.
pub fn render(
    document: &ValidatedAsyncApiDocument,
    config: &Config,
) -> Result<Vec<GeneratedFile>, GenerateError> {
    render_prepared(prepare(document, config)?, config)
}
