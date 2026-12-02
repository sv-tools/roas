//! Generate Rust and Go types from OpenAPI and AsyncAPI descriptions.
//!
//! For OpenAPI 2.0 / 3.0 / 3.1 / 3.2 descriptions, [`SourceDocument::parse`]
//! and [`validate`] normalize to OpenAPI 3.2 and validate; [`generate`] turns
//! that and a [`Config`] into a [`Generation`]. For AsyncAPI 2.6 / 3.0 / 3.1
//! descriptions, see [`asyncapi`], which mirrors the same pipeline and shares
//! every configuration, lowering, template, and writer primitive.
//!
//! ```no_run
//! use roas_codegen::{
//!     ConfigFile, Input, SourceDocument, Target, generate, generation_options, validate,
//! };
//! use url::Url;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let bytes = std::fs::read("openapi.json")?;
//! let document = SourceDocument::parse(Input::Json(bytes), Url::parse("file:///openapi.json")?)?;
//! let document = validate(document, generation_options())?;
//! let mut file = ConfigFile::default();
//! file.target = Some(Target::Rust);
//! let config = file.build()?;
//! let generation = generate(&document, &config)?;
//! for file in &generation.files {
//!     println!("{}: {} bytes", file.path.display(), file.contents.len());
//! }
//! for diagnostic in &generation.diagnostics {
//!     eprintln!("{diagnostic}");
//! }
//! # Ok(()) }
//! ```

pub mod asyncapi;
mod checks;
mod config;
mod diagnostic;
mod front;
mod generate;
mod go;
mod ir;
mod lower;
mod pattern;
mod report;
mod rust;
mod source;
mod templates;
mod validate;
mod write;
mod yaml_value;

pub use config::{
    AsyncApiConfig, AsyncApiConfigFile, Config, ConfigError, ConfigFile, FieldConfig, GoConfig,
    GoConfigFile, Layout, RustConfig, RustConfigFile, Substitution, Target, TypeConfig,
    TypeSpelling, rust_module_name,
};
pub use diagnostic::{Diagnostic, DiagnosticKind, SchemaId, Severity};
pub use generate::{
    Dependencies, GenerateError, GeneratedFile, Generation, TemplateContext, generate, render,
    scaffold, template_context,
};
pub use go::GoDependency;
pub use go::naming::go_file_name;
pub use rust::RustDependency;
pub use source::{Fidelity, Input, SourceDocument, SourceError, SourceVersion};
pub use templates::{TEMPLATE_API, TEMPLATE_MANIFEST};
pub use validate::{SourceValidationError, ValidatedSourceDocument, generation_options, validate};
pub use write::{CheckReport, WriteError, WriteOptions, WriteReport, check, manifest_name, write};
