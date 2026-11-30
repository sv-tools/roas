//! Parsing and version normalization for AsyncAPI descriptions.

use crate::diagnostic::{Diagnostic, DiagnosticKind, SchemaId, Severity};
use crate::source::{Fidelity, Input, parse_yaml};
use roas_asyncapi::v3_0::from_v2_6::{ConversionReport, NoteKind};
use roas_asyncapi::{v2_6, v3_0, v3_1};
use std::fmt;
use thiserror::Error;
use url::Url;

/// The AsyncAPI version a description was written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AsyncApiVersion {
    V2_6,
    V3_0,
    V3_1,
}

impl AsyncApiVersion {
    fn detect(raw: &serde_json::Value) -> Result<Self, AsyncApiSourceError> {
        let Some(object) = raw.as_object() else {
            return Err(AsyncApiSourceError::NotAnObject);
        };
        let Some(version) = object.get("asyncapi") else {
            return Err(AsyncApiSourceError::NoVersion);
        };
        match version.as_str() {
            Some("2.6.0") => Ok(AsyncApiVersion::V2_6),
            Some("3.0.0") => Ok(AsyncApiVersion::V3_0),
            Some("3.1.0") => Ok(AsyncApiVersion::V3_1),
            _ => Err(AsyncApiSourceError::UnknownVersion {
                value: version.to_string(),
            }),
        }
    }
}

impl fmt::Display for AsyncApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AsyncApiVersion::V2_6 => "AsyncAPI 2.6",
            AsyncApiVersion::V3_0 => "AsyncAPI 3.0",
            AsyncApiVersion::V3_1 => "AsyncAPI 3.1",
        })
    }
}

/// Why an AsyncAPI input could not become an [`AsyncApiDocument`].
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AsyncApiSourceError {
    #[error("the input is not valid JSON")]
    Json(#[source] serde_json::Error),
    /// The YAML reader rejected the input: a syntax error, a duplicate
    /// mapping key, or a document past the reader's size and alias budget.
    #[error("the input is not valid YAML")]
    Yaml(#[source] serde_saphyr::Error),
    #[error("an AsyncAPI description must be a JSON object")]
    NotAnObject,
    #[error("`asyncapi` is not present, so the version is unknown")]
    NoVersion,
    #[error("`asyncapi: {value}` is not a supported version (expected 2.6.0, 3.0.0, or 3.1.0)")]
    UnknownVersion { value: String },
    #[error("the input is not a valid {version} description")]
    Parse {
        version: AsyncApiVersion,
        #[source]
        source: serde_json::Error,
    },
}

/// An AsyncAPI description, parsed and normalized to AsyncAPI 3.1, together
/// with the raw source it came from.
#[derive(Debug, Clone)]
pub struct AsyncApiDocument {
    uri: Url,
    version: AsyncApiVersion,
    fidelity: Fidelity,
    raw: serde_json::Value,
    document: v3_1::Document,
    normalization: Vec<Diagnostic>,
}

impl AsyncApiDocument {
    /// Detect the AsyncAPI version, parse the typed model at that version,
    /// and normalize to AsyncAPI 3.1.
    ///
    /// `uri` identifies the document in every [`SchemaId`](crate::SchemaId)
    /// it produces. Input with no natural URI takes a synthetic one, by
    /// convention `stdin:///`.
    pub fn parse(input: Input, uri: Url) -> Result<AsyncApiDocument, AsyncApiSourceError> {
        let (raw, fidelity) = match input {
            Input::Json(bytes) => {
                let value = serde_json::from_slice(&bytes).map_err(AsyncApiSourceError::Json)?;
                let fidelity = if cfg!(feature = "exact-numbers") {
                    Fidelity::Exact
                } else {
                    Fidelity::F64
                };
                (value, fidelity)
            }
            Input::Yaml(bytes) => (
                parse_yaml(&bytes).map_err(AsyncApiSourceError::Yaml)?,
                Fidelity::F64,
            ),
            Input::Value(value) => (value, Fidelity::Unknown),
        };
        let version = AsyncApiVersion::detect(&raw)?;
        let parse = |source| AsyncApiSourceError::Parse { version, source };
        let mut normalization = Vec::new();
        let document = match version {
            AsyncApiVersion::V2_6 => {
                let doc: v2_6::Document = serde_json::from_value(raw.clone()).map_err(parse)?;
                let (v30, report) = v3_0::from_v2_6::convert(doc);
                record_v2_6_losses(&report, &uri, &mut normalization);
                v3_1::Document::from(v30)
            }
            AsyncApiVersion::V3_0 => {
                let doc: v3_0::Document = serde_json::from_value(raw.clone()).map_err(parse)?;
                v3_1::Document::from(doc)
            }
            AsyncApiVersion::V3_1 => serde_json::from_value(raw.clone()).map_err(parse)?,
        };
        Ok(AsyncApiDocument {
            uri,
            version,
            fidelity,
            raw,
            document,
            normalization,
        })
    }

    /// The document's identity.
    pub fn uri(&self) -> &Url {
        &self.uri
    }

    /// The AsyncAPI version the description was written in — not the version
    /// [`spec`](Self::spec) is at, which is always 3.1.
    pub fn version(&self) -> AsyncApiVersion {
        self.version
    }

    /// How faithfully the numbers reflect what was written.
    pub fn fidelity(&self) -> Fidelity {
        self.fidelity
    }

    /// The description exactly as given, before any conversion.
    pub fn raw(&self) -> &serde_json::Value {
        &self.raw
    }

    /// The description normalized to AsyncAPI 3.1.
    pub fn spec(&self) -> &v3_1::Document {
        &self.document
    }

    /// Any normalization diagnostics recorded while upconverting to 3.1.
    pub fn normalization(&self) -> &[Diagnostic] {
        &self.normalization
    }
}

fn record_v2_6_losses(report: &ConversionReport, uri: &Url, out: &mut Vec<Diagnostic>) {
    for note in &report.notes {
        match &note.kind {
            NoteKind::NotConverted { what } => {
                let pointer = note_path_to_pointer(&note.at);
                out.push(Diagnostic {
                    severity: Severity::Warning,
                    kind: DiagnosticKind::NormalizationLoss {
                        keyword: (*what).to_owned(),
                    },
                    schema_id: SchemaId::new(uri.clone(), pointer.clone()),
                    pointer,
                    message: format!("AsyncAPI 2.6 -> 3.0 conversion could not carry `{what}`"),
                });
            }
            NoteKind::FieldsDropped { fields } if fields.iter().any(|f| f == "schemaFormat") => {
                let pointer = note_path_to_pointer(&note.at);
                out.push(Diagnostic {
                    severity: Severity::Warning,
                    kind: DiagnosticKind::NormalizationLoss {
                        keyword: "schemaFormat".into(),
                    },
                    schema_id: SchemaId::new(uri.clone(), pointer.clone()),
                    pointer,
                    message:
                        "AsyncAPI 2.6 -> 3.0 conversion dropped `schemaFormat` on a message trait"
                            .into(),
                });
            }
            _ => {}
        }
    }
}

fn note_path_to_pointer(at: &str) -> String {
    let trimmed = at
        .strip_prefix("#.")
        .unwrap_or(at.strip_prefix('#').unwrap_or(at));
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for segment in trimmed.split('.') {
        crate::diagnostic::push_token(&mut out, segment);
    }
    out
}
