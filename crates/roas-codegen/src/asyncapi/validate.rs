//! Validation step between parsing an AsyncAPI description and generating code.

use crate::asyncapi::source::AsyncApiDocument;
use crate::diagnostic::Diagnostic;
use crate::report;
use enumset::EnumSet;
use roas_asyncapi::validation::{Validate, ValidationError, ValidationOptions};
use std::fmt;
use thiserror::Error;

/// The `roas-asyncapi` validation checks that say nothing about the schemas
/// being generated: empty info title/version and unused channel parameters.
/// Generation starts from this set; a caller adds to it.
pub fn generation_options() -> EnumSet<ValidationOptions> {
    ValidationOptions::IgnoreEmptyInfoTitle
        | ValidationOptions::IgnoreEmptyInfoVersion
        | ValidationOptions::IgnoreUnusedChannelParameter
}

/// Validate an [`AsyncApiDocument`] with `roas-asyncapi`, deferring external
/// reference reporting to [`ValidatedAsyncApiDocument::diagnostics`].
///
/// [`ValidationOptions::ErrorOnExternalReference`] is always cleared before
/// validating so external `$ref`s are surfaced as structured codegen
/// diagnostics rather than aborting validation for the whole document.
///
/// On failure the document comes back inside the error so nothing parsed is
/// lost.
pub fn validate(
    document: AsyncApiDocument,
    mut options: EnumSet<ValidationOptions>,
) -> Result<ValidatedAsyncApiDocument, AsyncApiValidationError> {
    options.remove(ValidationOptions::ErrorOnExternalReference);
    match document.spec().validate(options) {
        Ok(()) => Ok(ValidatedAsyncApiDocument { document }),
        Err(error) => Err(AsyncApiValidationError {
            document: Box::new(document),
            errors: error.errors,
        }),
    }
}

/// An [`AsyncApiDocument`] that passed [`validate`].
#[derive(Debug, Clone)]
pub struct ValidatedAsyncApiDocument {
    document: AsyncApiDocument,
}

impl ValidatedAsyncApiDocument {
    /// The document itself.
    pub fn document(&self) -> &AsyncApiDocument {
        &self.document
    }

    /// Give the document back, dropping the proof of validation.
    pub fn into_document(self) -> AsyncApiDocument {
        self.document
    }

    /// Everything the generator has to say before generating: any
    /// normalization notes and every reference restriction in the source.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut out = self.document.normalization().to_vec();
        report::asyncapi_reference_restrictions(self.document.raw(), self.document.uri(), &mut out);
        out.sort_by(|a, b| a.pointer.cmp(&b.pointer).then(a.severity.cmp(&b.severity)));
        out
    }
}

impl std::ops::Deref for ValidatedAsyncApiDocument {
    type Target = AsyncApiDocument;

    fn deref(&self) -> &AsyncApiDocument {
        &self.document
    }
}

/// The AsyncAPI description failed `roas-asyncapi` validation. The document is
/// returned rather than consumed so it can be inspected or validated again
/// with other options.
#[derive(Debug, Error)]
#[non_exhaustive]
pub struct AsyncApiValidationError {
    pub document: Box<AsyncApiDocument>,
    pub errors: Vec<ValidationError>,
}

impl fmt::Display for AsyncApiValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is not a valid {} description: {} error(s)",
            self.document.uri(),
            self.document.version(),
            self.errors.len()
        )?;
        for error in &self.errors {
            write!(f, "\n- {error}")?;
        }
        Ok(())
    }
}
