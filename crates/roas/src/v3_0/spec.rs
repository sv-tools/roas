//! The root document object of the OpenAPI v3.0.X specification.

use crate::common::helpers::{
    validate_not_visited, validate_required_string, validate_unknown_fields,
};
use crate::common::reference::{
    RefOr, ResolveReference, decode_pointer_key, resolve_in_map, resolved_in_map,
};
use crate::common::schema_pointer::{Hop, follow_schema};
use crate::loader::Loader;
use crate::v3_0::callback::Callback;
use crate::v3_0::components::Components;
use crate::v3_0::example::Example;
use crate::v3_0::external_documentation::ExternalDocumentation;
use crate::v3_0::header::Header;
use crate::v3_0::info::Info;
use crate::v3_0::link::Link;
use crate::v3_0::parameter::Parameter;
use crate::v3_0::path_item::Paths;
use crate::v3_0::request_body::RequestBody;
use crate::v3_0::response::Response;
use crate::v3_0::schema::Schema;
use crate::v3_0::security_scheme::SecurityScheme;
use crate::v3_0::server::Server;
use crate::v3_0::tag::Tag;
use crate::v3_0::validation::{
    validate_path_item, validate_path_template_uniqueness, validate_security_requirements,
    validate_tag_uniqueness,
};
use crate::validation::{
    Context, InvalidComponentName, PushError, ValidateWithContext, check_component_name,
};
use crate::validation::{Error, Options, Validate};
use enumset::EnumSet;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fmt::{Display, Formatter};

/// This is the root document object of the OpenAPI document.
///
/// Specification example:
///
/// ```yaml
/// openapi: "3.0.4"
/// info:
///   version: 1.0.0
///   title: Swagger Petstore
///   license:
///     name: MIT
/// servers:
///   - url: https://petstore.swagger.io/v1
/// paths:
///   /pets:
///     get:
///       summary: List all pets
///       operationId: listPets
///       tags:
///         - pets
///       parameters:
///         - name: limit
///           in: query
///           description: How many items to return at one time (max 100)
///           required: false
///           schema:
///             type: integer
///             maximum: 100
///             format: int32
///       responses:
///         '200':
///           description: A paged array of pets
///           headers:
///             x-next:
///               description: A link to the next page of responses
///               schema:
///                 type: string
///           content:
///             application/json:    
///               schema:
///                 $ref: "#/components/schemas/Pets"
///         default:
///           description: unexpected error
///           content:
///             application/json:
///               schema:
///                 $ref: "#/components/schemas/Error"
///     post:
///       summary: Create a pet
///       operationId: createPets
///       tags:
///         - pets
///       responses:
///         '201':
///           description: Null response
///         default:
///           description: unexpected error
///           content:
///             application/json:
///               schema:
///                 $ref: "#/components/schemas/Error"
///   /pets/{petId}:
///     get:
///       summary: Info for a specific pet
///       operationId: showPetById
///       tags:
///         - pets
///       parameters:
///         - name: petId
///           in: path
///           required: true
///           description: The id of the pet to retrieve
///           schema:
///             type: string
///       responses:
///         '200':
///           description: Expected response to a valid request
///           content:
///             application/json:
///               schema:
///                 $ref: "#/components/schemas/Pet"
///         default:
///           description: unexpected error
///           content:
///             application/json:
///               schema:
///                 $ref: "#/components/schemas/Error"
/// components:
///   schemas:
///     Pet:
///       type: object
///       required:
///         - id
///         - name
///       properties:
///         id:
///           type: integer
///           format: int64
///         name:
///           type: string
///         tag:
///           type: string
///     Pets:
///       type: array
///       maxItems: 100
///       items:
///         $ref: "#/components/schemas/Pet"
///     Error:
///       type: object
///       required:
///         - code
///         - message
///       properties:
///         code:
///           type: integer
///           format: int32
///         message:
///           type: string
/// ```
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Spec {
    /// **Required** This string MUST be the semantic version number of the OpenAPI Specification
    /// version that the OpenAPI document uses.
    /// The openapi field SHOULD be used by tooling specifications and clients to interpret
    /// the OpenAPI document.
    /// This is not related to the API info.version string.
    ///
    /// The value MUST match the OAS 3.0 schema pattern
    /// `^3\.0\.\d+(-.+)?$`, i.e. any `3.0.x` patch release with an
    /// optional prerelease suffix.
    /// The bare `3.0` short alias is also accepted on the wire and
    /// normalised to `3.0.4`. See [`Version`] for constructors and the
    /// `FromStr` / `TryFrom<&str>` parsers used to build arbitrary
    /// schema-conformant values programmatically.
    pub openapi: Version,

    /// **Required** Provides metadata about the API.
    /// The metadata MAY be used by tooling as required.
    pub info: Info,

    /// An array of Server Objects, which provide connectivity information to a target server.
    /// If the servers property is not provided, or is an empty array,
    /// the default value would be a Server Object with a url value of /.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub servers: Option<Vec<Server>>,

    /// **Required** The available paths and operations for the API.
    ///
    /// A relative path to an individual endpoint.
    /// The field name MUST begin with a forward slash (`/`).
    /// The path is appended (no relative URL resolution) to the expanded URL
    /// from the `Server Object`’s `url` field in order to construct the full URL.
    /// Path templating is allowed.
    /// When matching URLs, concrete (non-templated) paths would be matched before
    /// their templated counterparts.
    /// Templated paths with the same hierarchy but different templated names MUST NOT exist
    /// as they are identical.
    /// In case of ambiguous matching, it’s up to the tooling to decide which one to use.
    ///
    /// Specification example:
    ///
    /// ```yaml
    /// /pets:
    ///   get:
    ///     description: Returns all pets from the system that the user has access to
    ///     responses:
    ///       '200':
    ///         description: A list of pets.
    ///         content:
    ///           application/json:
    ///             schema:
    ///               type: array
    ///               items:
    ///                 $ref: '#/components/schemas/pet'
    /// ```
    pub paths: Paths,

    /// An element to hold various schemas for the specification.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub components: Option<Components>,

    /// A declaration of which security mechanisms can be used across the API.
    /// The list of values includes alternative security requirement objects that can be used.
    /// Only one of the security requirement objects need to be satisfied to authorize a request.
    /// Individual operations can override this definition.
    /// To make security optional, an empty security requirement (`{}`) can be included in the array.
    ///
    /// Support of extensions is dropped for simplicity.
    ///
    /// Specification example:
    ///
    /// ```yaml
    /// - {}
    /// - petstore_auth:
    ///   - write:pets
    ///   - read:pets
    /// ```
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<Vec<BTreeMap<String, Vec<String>>>>,

    /// A list of tags used by the specification with additional metadata.
    /// The order of the tags can be used to reflect on their order by the parsing tools.
    /// Not all tags that are used by the Operation Object must be declared.
    /// The tags that are not declared MAY be organized randomly or based on the tools’ logic.
    /// Each tag name in the list MUST be unique.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<Tag>>,

    /// Additional external documentation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_docs: Option<ExternalDocumentation>,

    /// ReDoc/Redocly extension that groups tags in the side menu.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "x-tagGroups")]
    pub x_tag_groups: Option<Vec<TagGroup>>,

    /// This object MAY be extended with Specification Extensions.
    /// The field name MUST begin with `x-`, for example, `x-internal-id`.
    /// The value can be null, a primitive, an array or an object.
    ///
    /// Any other key the object does not define is kept here too, so the document round-trips;
    /// validation reports it unless [`crate::validation::Options::IgnoreUnknownFields`] is set.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, serde_json::Value>>,
}

/// ReDoc/Redocly `x-tagGroups` extension entry.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct TagGroup {
    /// **Required** The display name for the tag group.
    pub name: String,

    /// **Required** The tags included in the group.
    pub tags: Vec<String>,

    /// Additional fields on the `x-tagGroups` vendor-extension payload.
    /// Kept verbatim so the document round-trips; not reported as unknown OpenAPI fields.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, serde_json::Value>>,
}

/// The OpenAPI Specification version. Per the OAS 3.0 JSON Schema, the
/// `openapi` field matches `^3\.0\.\d+(-.+)?$` — any 3.0.x patch version,
/// optionally with a prerelease suffix. The bare `3.0` short alias is
/// accepted and normalised to `3.0.4`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version(String);

impl Default for Version {
    fn default() -> Self {
        Self("3.0.4".to_owned())
    }
}

impl Version {
    /// Convenience constructor for the `3.0.0` value.
    #[allow(non_snake_case)]
    pub fn V3_0_0() -> Self {
        Self("3.0.0".to_owned())
    }
    /// Convenience constructor for the `3.0.1` value.
    #[allow(non_snake_case)]
    pub fn V3_0_1() -> Self {
        Self("3.0.1".to_owned())
    }
    /// Convenience constructor for the `3.0.2` value.
    #[allow(non_snake_case)]
    pub fn V3_0_2() -> Self {
        Self("3.0.2".to_owned())
    }
    /// Convenience constructor for the `3.0.3` value.
    #[allow(non_snake_case)]
    pub fn V3_0_3() -> Self {
        Self("3.0.3".to_owned())
    }
    /// Convenience constructor for the canonical `3.0.4` value.
    #[allow(non_snake_case)]
    pub fn V3_0_4() -> Self {
        Self("3.0.4".to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for Version {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl serde::Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.0)
    }
}

/// Human-readable description of the OAS 3.0 version pattern, shared
/// by serde's `expected` payload and `InvalidVersion`'s `Display`.
/// The literal regex itself lives in [`matches_oas_3_0_version`] —
/// keep both in sync if either ever changes.
const VERSION_SCHEMA_DESCRIPTION: &str =
    "a version matching the OAS 3.0 schema pattern `^3\\.0\\.\\d+(-.+)?$`";

/// Single source of truth for the regex check. `lazy_regex::regex!`
/// requires a string literal so we can't host the pattern in a `const`,
/// but every parsing path goes through this one function.
fn matches_oas_3_0_version(s: &str) -> bool {
    lazy_regex::regex!(r"^3\.0\.\d+(-.+)?$").is_match(s)
}

impl<'de> serde::Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        // Delegate to `TryFrom<String>` so the owned `s` from serde
        // moves straight into `Version(s)` on success (no `to_owned`
        // round-trip). On failure, the offending string travels back
        // through `InvalidVersion` and is borrowed once for the serde
        // error message.
        Version::try_from(String::deserialize(de)?).map_err(|InvalidVersion(s)| {
            serde::de::Error::invalid_value(
                serde::de::Unexpected::Str(&s),
                &VERSION_SCHEMA_DESCRIPTION,
            )
        })
    }
}

/// Returned by `Version::from_str` / `TryFrom<&str>` when the input
/// does not match the OAS 3.0 schema pattern (see [`Version`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidVersion(pub String);

impl fmt::Display for InvalidVersion {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        write!(
            f,
            "version {:?} must be {VERSION_SCHEMA_DESCRIPTION}",
            self.0
        )
    }
}

impl std::error::Error for InvalidVersion {}

impl std::str::FromStr for Version {
    type Err = InvalidVersion;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "3.0" {
            return Ok(Version("3.0.4".to_owned()));
        }
        if matches_oas_3_0_version(s) {
            Ok(Version(s.to_owned()))
        } else {
            Err(InvalidVersion(s.to_owned()))
        }
    }
}

impl TryFrom<&str> for Version {
    type Error = InvalidVersion;
    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl TryFrom<String> for Version {
    type Error = InvalidVersion;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        // Move the input directly rather than borrowing and
        // reallocating. The `3.0` short alias still needs a fresh
        // `3.0.4` string; every other path consumes `s` in place.
        if s == "3.0" {
            return Ok(Version("3.0.4".to_owned()));
        }
        if matches_oas_3_0_version(&s) {
            Ok(Version(s))
        } else {
            Err(InvalidVersion(s))
        }
    }
}

impl ValidateWithContext<Spec> for Version {
    fn validate_with_context(&self, ctx: &mut Context<Spec>, path: String) {
        if !matches_oas_3_0_version(&self.0) {
            ctx.error(path, format_args!("must be {VERSION_SCHEMA_DESCRIPTION}"));
        }
    }
}

impl Spec {
    /// Insert a schema under `#/components/schemas/{name}` and return a `$ref` pointing to it.
    /// Replaces any existing entry with the same name.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_schema(
        &mut self,
        name: impl Into<String>,
        schema: impl Into<Schema>,
    ) -> Result<RefOr<Schema>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/schemas/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .schemas
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(schema.into()));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a response under `#/components/responses/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_response(
        &mut self,
        name: impl Into<String>,
        response: Response,
    ) -> Result<RefOr<Response>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/responses/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .responses
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(response));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a parameter under `#/components/parameters/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_parameter(
        &mut self,
        name: impl Into<String>,
        parameter: Parameter,
    ) -> Result<RefOr<Parameter>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/parameters/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .parameters
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(parameter));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert an example under `#/components/examples/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_example(
        &mut self,
        name: impl Into<String>,
        example: Example,
    ) -> Result<RefOr<Example>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/examples/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .examples
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(example));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a request body under `#/components/requestBodies/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_request_body(
        &mut self,
        name: impl Into<String>,
        request_body: RequestBody,
    ) -> Result<RefOr<RequestBody>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/requestBodies/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .request_bodies
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(request_body));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a header under `#/components/headers/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_header(
        &mut self,
        name: impl Into<String>,
        header: Header,
    ) -> Result<RefOr<Header>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/headers/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .headers
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(header));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a security scheme under `#/components/securitySchemes/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_security_scheme(
        &mut self,
        name: impl Into<String>,
        scheme: SecurityScheme,
    ) -> Result<RefOr<SecurityScheme>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/securitySchemes/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .security_schemes
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(scheme));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a link under `#/components/links/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_link(
        &mut self,
        name: impl Into<String>,
        link: Link,
    ) -> Result<RefOr<Link>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/links/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .links
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(link));
        Ok(RefOr::new_ref(reference))
    }

    /// Insert a callback under `#/components/callbacks/{name}` and return a `$ref` pointing to it.
    ///
    /// Returns an error if `name` does not match `^[a-zA-Z0-9.\-_]+$`.
    pub fn define_callback(
        &mut self,
        name: impl Into<String>,
        callback: Callback,
    ) -> Result<RefOr<Callback>, InvalidComponentName> {
        let name = name.into();
        check_component_name(&name)?;
        let reference = format!("#/components/callbacks/{name}");
        self.components
            .get_or_insert_with(Default::default)
            .callbacks
            .get_or_insert_with(Default::default)
            .insert(name, RefOr::new_item(callback));
        Ok(RefOr::new_ref(reference))
    }

    /// Lift the reusable inline components in the document into
    /// their matching `components.<bag>`, replacing each inline
    /// location with a `RefOr::Ref` to the new component. This
    /// covers `schemas`, `parameters`, `responses`,
    /// `requestBodies`, `headers`, `examples`, `links`, and
    /// `callbacks`.
    ///
    /// `PathItem` is not lifted — OAS 3.0 has no
    /// `components.pathItems` bag — so the walker descends into
    /// every `paths.<path>` (and `callback.paths.<expr>`) in place
    /// without rewriting the slot.
    ///
    /// Not every inline schema is worth a name. A schema carrying
    /// nothing beyond its type plus annotations (`description`,
    /// `example`, `examples`, `deprecated`, `readOnly`, `writeOnly`)
    /// stays inline: a `$ref` to a generated name for
    /// `{"type": "string"}` only makes the document longer to read.
    /// Objects, `allOf` / `anyOf` / `oneOf` / `not`, anything
    /// carrying `enum` values, and anything with a `title` (the
    /// author's own name for the schema, which collapse reuses as
    /// the component name) always lift — those are what a name and a
    /// `$ref` genuinely serve. In between sit constrained
    /// scalars (`format`, `pattern`, `maxLength`, `default`, …) and
    /// thin array wrappers; they lift only when the identical schema
    /// occurs more than once in the document, where dedup pays for
    /// the generated name. Schemas already written as a `$ref` are
    /// unaffected.
    ///
    /// Naming: a `Schema` uses its `title` when present; a
    /// `Parameter` uses a `<name><In>` hint (e.g., `limitQuery`,
    /// `idPath`). Anything without an authoritative name falls back
    /// to a sanitised path through the spec tree. Structurally
    /// identical components collapse to a single entry (strict
    /// canonical-JSON equality); every call site that previously held
    /// the inline shape gets the same `$ref`.
    ///
    /// When `loader` is `Some`, every external `$ref` (anything not
    /// starting with `#`) is fetched, parsed as the bag's concrete
    /// type, lifted via the same recursion + dedup pipeline, and
    /// rewritten as a local `#/components/<bag>/<name>` ref. The
    /// dedup map spans both inline and external sources.
    ///
    /// `info` and `openapi` are untouched. Pre-existing
    /// `components.<bag>` entries keep their names but their own
    /// nested inline children (schemas inside parameters, etc.) are
    /// still lifted.
    ///
    /// Errors come from two sources: the loader (fetch / parse /
    /// pointer-not-found via [`CollapseError::External`]) and serde
    /// serialization for the dedup map (in practice infallible for
    /// every component type in this crate, but exposed via
    /// [`CollapseError::Serialize`] rather than panicked on).
    ///
    /// [`CollapseError`]: crate::v3_0::collapse::CollapseError
    /// [`CollapseError::External`]: crate::v3_0::collapse::CollapseError::External
    /// [`CollapseError::Serialize`]: crate::v3_0::collapse::CollapseError::Serialize
    pub fn collapse(
        &mut self,
        loader: Option<&mut Loader>,
    ) -> Result<(), crate::v3_0::collapse::CollapseError> {
        crate::v3_0::collapse::collapse_spec(self, loader)
    }
}

impl ResolveReference<Response> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Response> {
        self.components
            .as_ref()
            .and_then(|x| resolve_in_map(self, reference, "#/components/responses/", &x.responses))
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/responses/", &x.responses)
        })
    }
}

impl ResolveReference<Parameter> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Parameter> {
        self.components.as_ref().and_then(|x| {
            resolve_in_map(self, reference, "#/components/parameters/", &x.parameters)
        })
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/parameters/", &x.parameters)
        })
    }
}

impl ResolveReference<RequestBody> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&RequestBody> {
        self.components.as_ref().and_then(|x| {
            resolve_in_map(
                self,
                reference,
                "#/components/requestBodies/",
                &x.request_bodies,
            )
        })
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(
                self,
                reference,
                "#/components/requestBodies/",
                &x.request_bodies,
            )
        })
    }
}

impl ResolveReference<Header> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Header> {
        self.components
            .as_ref()
            .and_then(|x| resolve_in_map(self, reference, "#/components/headers/", &x.headers))
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/headers/", &x.headers)
        })
    }
}

/// Schemas, through `#/components/schemas/<name>` and any subschema
/// below one (`…/properties/<name>`, `…/items`, `…/allOf/<i>`, …).
impl ResolveReference<Schema> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Schema> {
        self.follow_schema(reference).0
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.follow_schema(reference).1
    }
}

impl Spec {
    fn follow_schema<'a, 'r>(&'a self, reference: &'r str) -> (Option<&'a Schema>, &'r str)
    where
        'a: 'r,
    {
        follow_schema(reference, "#/components/schemas/", |name| {
            self.components
                .as_ref()?
                .schemas
                .as_ref()?
                .get(name)
                .map(Hop::from)
        })
    }
}

impl ResolveReference<Example> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Example> {
        self.components
            .as_ref()
            .and_then(|x| resolve_in_map(self, reference, "#/components/examples/", &x.examples))
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/examples/", &x.examples)
        })
    }
}

impl ResolveReference<Callback> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Callback> {
        self.components
            .as_ref()
            .and_then(|x| resolve_in_map(self, reference, "#/components/callbacks/", &x.callbacks))
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/callbacks/", &x.callbacks)
        })
    }
}

impl ResolveReference<Link> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Link> {
        self.components
            .as_ref()
            .and_then(|x| resolve_in_map(self, reference, "#/components/links/", &x.links))
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(self, reference, "#/components/links/", &x.links)
        })
    }
}

impl ResolveReference<SecurityScheme> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&SecurityScheme> {
        self.components.as_ref().and_then(|x| {
            resolve_in_map(
                self,
                reference,
                "#/components/securitySchemes/",
                &x.security_schemes,
            )
        })
    }

    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        self.components.as_ref().map_or(reference, |x| {
            resolved_in_map(
                self,
                reference,
                "#/components/securitySchemes/",
                &x.security_schemes,
            )
        })
    }
}

impl ResolveReference<Tag> for Spec {
    fn resolve_reference(&self, reference: &str) -> Option<&Tag> {
        let tags = self.tags.as_ref()?;
        if let Some(key) = decode_pointer_key(reference, "#/tags/")
            && let Some(tag) = tags.iter().find(|x| x.name == key)
        {
            return Some(tag);
        }
        let raw = reference.strip_prefix("#/tags/")?;
        tags.iter().find(|x| x.name == raw)
    }
}

fn walk_path_item_ops<'a>(
    item: &'a crate::v3_0::path_item::PathItem,
    location: String,
    spec: &'a Spec,
    out: &mut Vec<(&'a crate::v3_0::operation::Operation, String)>,
    seen_cb: &mut std::collections::HashSet<*const Callback>,
) {
    if let Some(operations) = &item.operations {
        for (method, op) in operations {
            walk_op(op, format!("{location}.{method}"), spec, out, seen_cb);
        }
    }
}

fn walk_op<'a>(
    op: &'a crate::v3_0::operation::Operation,
    op_loc: String,
    spec: &'a Spec,
    out: &mut Vec<(&'a crate::v3_0::operation::Operation, String)>,
    seen_cb: &mut std::collections::HashSet<*const Callback>,
) {
    out.push((op, op_loc.clone()));
    if let Some(cbs) = &op.callbacks {
        for (cb_name, cb_ref) in cbs {
            if let Ok(cb) = cb_ref.get_item(spec)
                && seen_cb.insert(cb as *const Callback)
            {
                for (expr, pi) in &cb.paths {
                    walk_path_item_ops(
                        pi,
                        format!("{op_loc}.callbacks[{cb_name}][{expr}]"),
                        spec,
                        out,
                        seen_cb,
                    );
                }
            }
        }
    }
}

impl Spec {
    fn validate_inner<'a>(
        &'a self,
        options: EnumSet<Options>,
        loader: Option<&'a mut Loader>,
    ) -> Result<(), Error> {
        let mut ctx = match loader {
            Some(l) => Context::new(self, options).with_loader(l),
            None => Context::new(self, options),
        };
        validate_unknown_fields(&self.extensions, &mut ctx, "#");

        self.openapi
            .validate_with_context(&mut ctx, "#.openapi".to_owned());
        self.info
            .validate_with_context(&mut ctx, "#.info".to_owned());

        if let Some(servers) = &self.servers {
            for (i, server) in servers.iter().enumerate() {
                server.validate_with_context(&mut ctx, format!("#.servers[{i}]"))
            }
        }

        // Memorize all operationIds across paths and callbacks upfront so
        // Link.operationId checks can resolve targets and document-wide
        // uniqueness covers callbacks too.
        let mut found: Vec<(&crate::v3_0::operation::Operation, String)> = Vec::new();
        let mut seen_cb: std::collections::HashSet<*const Callback> =
            std::collections::HashSet::new();
        for (name, item) in self.paths.iter() {
            walk_path_item_ops(
                item,
                format!("paths[{name}]"),
                self,
                &mut found,
                &mut seen_cb,
            );
        }
        if let Some(cbs) = self.components.as_ref().and_then(|c| c.callbacks.as_ref()) {
            for (cb_name, cb_ref) in cbs {
                if let Ok(cb) = cb_ref.get_item(self)
                    && seen_cb.insert(cb as *const Callback)
                {
                    for (expr, pi) in &cb.paths {
                        walk_path_item_ops(
                            pi,
                            format!("components.callbacks[{cb_name}][{expr}]"),
                            self,
                            &mut found,
                            &mut seen_cb,
                        );
                    }
                }
            }
        }
        for (operation, location) in found {
            if let Some(operation_id) = &operation.operation_id
                && !ctx
                    .visited
                    .insert(format!("#/paths/operations/{operation_id}"))
                && !ctx.is_option(Options::IgnoreNonUniqOperationIDs)
            {
                ctx.error(
                    "#".to_owned(),
                    format!(".{location}.operationId: `{operation_id}` already in use"),
                );
            }
        }

        // Top-level security: visit referenced schemes (so unused-detection
        // doesn't fault on schemes the API actually requires) and run the
        // scope-by-scheme-type checks.
        if let Some(sec) = &self.security {
            validate_security_requirements(&mut ctx, "#.security", sec);
        }

        // Equivalent-template detection: `/pets/{id}` and `/pets/{name}`
        // collapse to the same canonical shape.
        validate_path_template_uniqueness(&mut ctx, &self.paths.paths);

        for (name, item) in self.paths.iter() {
            let path = format!("#.paths[{name}]");
            if !name.starts_with('/') {
                ctx.error(path.clone(), "must start with `/`");
            }
            item.validate_with_context(&mut ctx, path.clone());
            validate_path_item(&mut ctx, name, &path, item);
        }

        if let Some(components) = &self.components {
            components.validate_with_context(&mut ctx, "#.components".to_owned());
        }

        if let Some(docs) = &self.external_docs {
            docs.validate_with_context(&mut ctx, "#.externalDocs".to_owned())
        }

        if let Some(tag_groups) = &self.x_tag_groups {
            for (i, tag_group) in tag_groups.iter().enumerate() {
                tag_group.validate_with_context(&mut ctx, format!("#.x-tagGroups[{i}]"));
            }
        }

        if let Some(tags) = &self.tags {
            validate_tag_uniqueness(&mut ctx, tags);
            for tag in tags.iter() {
                let path = format!("#/tags/{}", tag.name);
                validate_not_visited(tag, &mut ctx, Options::IgnoreUnusedTags, path);
            }
        }

        ctx.into()
    }
}

impl Validate for Spec {
    fn validate(
        &self,
        options: EnumSet<Options>,
        loader: Option<&mut Loader>,
    ) -> Result<(), Error> {
        self.validate_inner(options, loader)
    }
}

impl ValidateWithContext<Spec> for TagGroup {
    fn validate_with_context(&self, ctx: &mut Context<Spec>, path: String) {
        // `x-tagGroups` is a vendor-extension payload, so additional keys are
        // preserved without unknown-field errors.
        validate_required_string(&self.name, ctx, format!("{path}.name"));
        for (i, tag) in self.tags.iter().enumerate() {
            validate_required_string(tag, ctx, format!("{path}.tags[{i}]"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_refs_reach_into_subschemas() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": { "title": "T", "version": "1" },
            "paths": {},
            "components": { "schemas": {
                "Pet": {
                    "type": "object",
                    "properties": {
                        "owner": { "$ref": "#/components/schemas/Owner" },
                        "a/b": { "type": "string" },
                        "tags": { "type": "array", "items": { "type": "boolean" } }
                    },
                    "additionalProperties": { "type": "integer" }
                },
                "Owner": { "type": "object", "properties": { "name": { "type": "string" } } },
                "Combined": { "allOf": [ { "$ref": "#/components/schemas/Pet" }, { "type": "number" } ] },
                "Alias": { "$ref": "#/components/schemas/Pet/properties/owner" },
                "Loop": { "$ref": "#/components/schemas/Loop" }
            } }
        }))
        .unwrap();
        let schema_type = |reference: &str| {
            RefOr::<Schema>::new_ref(reference)
                .get_item(&spec)
                .ok()
                .map(|s| serde_json::to_value(s).unwrap()["type"].clone())
        };
        let resolved = |reference: &str| {
            RefOr::<Schema>::new_ref(reference)
                .resolved_ref(&spec)
                .map(str::to_owned)
        };

        assert_eq!(
            schema_type("#/components/schemas/Pet/properties/owner"),
            Some("object".into())
        );
        assert_eq!(
            resolved("#/components/schemas/Pet/properties/owner").as_deref(),
            Some("#/components/schemas/Owner")
        );
        assert_eq!(
            schema_type("#/components/schemas/Owner/properties/name"),
            Some("string".into())
        );
        assert_eq!(
            schema_type("#/components/schemas/Pet/properties/a~1b"),
            Some("string".into())
        );
        assert_eq!(
            schema_type("#/components/schemas/Pet/properties/tags/items"),
            Some("boolean".into())
        );
        assert_eq!(
            schema_type("#/components/schemas/Pet/additionalProperties"),
            Some("integer".into())
        );
        assert_eq!(
            schema_type("#/components/schemas/Combined/allOf/1"),
            Some("number".into())
        );
        assert_eq!(
            schema_type("#/components/schemas/Alias"),
            Some("object".into())
        );
        assert_eq!(
            resolved("#/components/schemas/Alias").as_deref(),
            Some("#/components/schemas/Owner")
        );

        // A pointer walks the document as written: not through a `$ref`.
        assert_eq!(
            schema_type("#/components/schemas/Combined/allOf/0/properties/owner"),
            None
        );
        assert_eq!(
            schema_type("#/components/schemas/Pet/properties/missing"),
            None
        );
        assert_eq!(schema_type("#/components/schemas/Combined/allOf/01"), None);
        assert_eq!(schema_type("#/components/schemas/Pet/items"), None);
        assert_eq!(schema_type("#/components/schemas/Loop"), None);
        assert_eq!(
            resolved("#/components/schemas/Loop").as_deref(),
            Some("#/components/schemas/Loop")
        );
        assert_eq!(schema_type("#/components/schemas/Missing"), None);
        assert_eq!(schema_type("#/components/schemas/"), None);
        assert_eq!(schema_type("#/elsewhere/Pet"), None);
    }
    use crate::validation::IGNORE_UNUSED;
    use crate::validation::ValidationErrorsExt;

    #[test]
    fn resolved_ref_follows_component_aliases_of_every_kind() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": { "title": "T", "version": "1" },
            "paths": {},
            "components": {
                "responses": {
                    "A": { "$ref": "#/components/responses/B" },
                    "B": { "$ref": "#/components/responses/C" }
                },
                "parameters": {
                    "A": { "$ref": "#/components/parameters/B" },
                    "B": { "$ref": "#/components/parameters/C" }
                },
                "requestBodies": {
                    "A": { "$ref": "#/components/requestBodies/B" },
                    "B": { "$ref": "#/components/requestBodies/C" }
                },
                "headers": {
                    "A": { "$ref": "#/components/headers/B" },
                    "B": { "$ref": "#/components/headers/C" }
                },
                "schemas": {
                    "A": { "$ref": "#/components/schemas/B" },
                    "B": { "$ref": "#/components/schemas/C" }
                },
                "examples": {
                    "A": { "$ref": "#/components/examples/B" },
                    "B": { "$ref": "#/components/examples/C" }
                },
                "callbacks": {
                    "A": { "$ref": "#/components/callbacks/B" },
                    "B": { "$ref": "#/components/callbacks/C" }
                },
                "links": {
                    "A": { "$ref": "#/components/links/B" },
                    "B": { "$ref": "#/components/links/C" }
                },
                "securitySchemes": {
                    "A": { "$ref": "#/components/securitySchemes/B" },
                    "B": { "$ref": "#/components/securitySchemes/C" }
                }
            }
        }))
        .unwrap();
        assert_eq!(
            RefOr::<Response>::new_ref("#/components/responses/A").resolved_ref(&spec),
            Some("#/components/responses/C"),
            "responses"
        );
        assert_eq!(
            RefOr::<Parameter>::new_ref("#/components/parameters/A").resolved_ref(&spec),
            Some("#/components/parameters/C"),
            "parameters"
        );
        assert_eq!(
            RefOr::<RequestBody>::new_ref("#/components/requestBodies/A").resolved_ref(&spec),
            Some("#/components/requestBodies/C"),
            "requestBodies"
        );
        assert_eq!(
            RefOr::<Header>::new_ref("#/components/headers/A").resolved_ref(&spec),
            Some("#/components/headers/C"),
            "headers"
        );
        assert_eq!(
            RefOr::<Schema>::new_ref("#/components/schemas/A").resolved_ref(&spec),
            Some("#/components/schemas/C"),
            "schemas"
        );
        assert_eq!(
            RefOr::<Example>::new_ref("#/components/examples/A").resolved_ref(&spec),
            Some("#/components/examples/C"),
            "examples"
        );
        assert_eq!(
            RefOr::<Callback>::new_ref("#/components/callbacks/A").resolved_ref(&spec),
            Some("#/components/callbacks/C"),
            "callbacks"
        );
        assert_eq!(
            RefOr::<Link>::new_ref("#/components/links/A").resolved_ref(&spec),
            Some("#/components/links/C"),
            "links"
        );
        assert_eq!(
            RefOr::<SecurityScheme>::new_ref("#/components/securitySchemes/A").resolved_ref(&spec),
            Some("#/components/securitySchemes/C"),
            "securitySchemes"
        );
        // Without components, a reference is reported as written.
        let bare: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": { "title": "T", "version": "1" },
            "paths": {}
        }))
        .unwrap();
        assert_eq!(
            RefOr::<Response>::new_ref("#/components/responses/A").resolved_ref(&bare),
            Some("#/components/responses/A")
        );
    }

    #[test]
    fn validate_with_loader_resolves_external_schema_ref() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.0",
            "info": { "title": "test", "version": "1.0" },
            "paths": {},
            "components": {
                "schemas": {
                    "PetRef": { "$ref": "external.json#/Pet" }
                }
            }
        }))
        .expect("spec must parse");

        let err = spec
            .validate(IGNORE_UNUSED, None)
            .expect_err("external ref must error when no loader is attached");
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("external.json#/Pet") && e.contains("not supported")),
            "expected `not supported` error, got: {:?}",
            err.errors,
        );

        let mut loader = Loader::new();
        loader
            .preload_resource(
                "external.json",
                serde_json::json!({
                    "Pet": { "type": "object", "properties": {} }
                }),
            )
            .expect("preload must succeed");
        spec.validate(IGNORE_UNUSED, Some(&mut loader))
            .expect("validation must succeed when external ref is preloaded");

        let mut empty_loader = Loader::new();
        let err = spec
            .validate(IGNORE_UNUSED, Some(&mut empty_loader))
            .expect_err("missing fetcher must surface as a validation error");
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("external.json#/Pet") && e.contains("failed to resolve")),
            "expected `failed to resolve` error, got: {:?}",
            err.errors,
        );
    }

    #[test]
    fn test_version_deserialize() {
        assert_eq!(
            serde_json::from_value::<Version>(serde_json::json!("3.0.0")).unwrap(),
            Version::V3_0_0(),
            "correct openapi version",
        );
        assert_eq!(
            serde_json::from_value::<Version>(serde_json::json!("3.0")).unwrap(),
            Version::V3_0_4(),
            "3.0 openapi version",
        );
        assert_eq!(
            serde_json::from_value::<Version>(serde_json::json!("foo"))
                .unwrap_err()
                .to_string(),
            "invalid value: string \"foo\", expected a version matching the OAS 3.0 schema pattern `^3\\.0\\.\\d+(-.+)?$`",
            "foo as openapi version",
        );
        assert_eq!(
            serde_json::from_value::<Version>(serde_json::json!("3.0.99")).unwrap(),
            Version("3.0.99".to_owned()),
            "future patch is accepted by the schema regex",
        );
        assert_eq!(
            serde_json::from_value::<Version>(serde_json::json!("3.0.0-rc1")).unwrap(),
            Version("3.0.0-rc1".to_owned()),
            "prerelease suffix is accepted by the schema regex",
        );
        assert_eq!(
            serde_json::from_value::<Spec>(serde_json::json!({
                "openapi": "3.0.4",
                "info": {
                    "title": "foo",
                    "version": "1",
                },
                "paths": {},
            }))
            .unwrap()
            .openapi,
            Version::V3_0_4(),
            "3.0.4 spec.openapi",
        );
        assert_eq!(
            serde_json::from_value::<Spec>(serde_json::json!({
                "openapi": "3.0",
                "info": {
                    "title": "foo",
                    "version": "1",
                },
                "paths": {},
            }))
            .unwrap()
            .openapi,
            Version::V3_0_4(),
            "3.0 spec.openapi",
        );
        assert_eq!(
            serde_json::from_value::<Spec>(serde_json::json!({
                "openapi": "",
                "info": {
                    "title": "foo",
                    "version": "1",
                },
                "paths": {},
            }))
            .unwrap_err()
            .to_string(),
            "invalid value: string \"\", expected a version matching the OAS 3.0 schema pattern `^3\\.0\\.\\d+(-.+)?$`",
            "empty spec.openapi",
        );
        assert_eq!(
            serde_json::from_value::<Spec>(serde_json::json!({
                "info": {
                    "title": "foo",
                    "version": "1",
                },
                "paths": {},
            }))
            .unwrap_err()
            .to_string(),
            "missing field `openapi`",
            "missing spec.openapi",
        );
    }

    #[test]
    fn test_version_serialize() {
        assert_eq!(
            serde_json::to_string(&Version::V3_0_0()).unwrap(),
            r#""3.0.0""#,
        );
        assert_eq!(
            serde_json::to_string(&Version::default()).unwrap(),
            r#""3.0.4""#,
        );
    }

    #[test]
    fn test_version_validate() {
        // Every constructible `Version` is schema-conformant and
        // therefore validates clean.
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        Version::default().validate_with_context(&mut ctx, "#.openapi".to_owned());
        Version::V3_0_0().validate_with_context(&mut ctx, "#.openapi".to_owned());
        Version::V3_0_4().validate_with_context(&mut ctx, "#.openapi".to_owned());
        "3.0.99"
            .parse::<Version>()
            .unwrap()
            .validate_with_context(&mut ctx, "#.openapi".to_owned());
        assert!(ctx.errors.is_empty(), "errors: {:?}", ctx.errors);
    }

    #[test]
    fn test_version_validate_rejects_invalid() {
        // The inner `String` is private, so external code can't build
        // a malformed `Version`. Inside the module we can — exercise
        // the rejection branch so the contract is locked in.
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        Version("garbage".to_owned()).validate_with_context(&mut ctx, "#.openapi".to_owned());
        assert_eq!(ctx.errors.len(), 1);
        assert!(
            ctx.errors[0].contains("#.openapi") && ctx.errors[0].contains("3\\.0\\.\\d+(-.+)?$"),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn test_spec_validate_surfaces_invalid_openapi() {
        let mut spec = Spec {
            openapi: Version("3.5.0".to_owned()),
            ..Default::default()
        };
        // Make every other field acceptable so the only error is the
        // openapi-pattern violation we're forcing.
        spec.info.title = "test".to_owned();
        spec.info.version = "1".to_owned();
        let err = spec.validate(Options::new(), None).unwrap_err();
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("#.openapi") && e.contains("3\\.0\\.\\d+(-.+)?$")),
            "Spec::validate surfaces the openapi error: {:?}",
            err.errors
        );
    }

    #[test]
    fn test_version_try_from_string_normalizes_short_alias() {
        // The move-friendly `TryFrom<String>` path special-cases the
        // bare `3.0` alias and yields the canonical `3.0.4` value.
        let v: Version = "3.0".to_owned().try_into().unwrap();
        assert_eq!(v, Version::V3_0_4());
        // And rejects garbage by moving the input into the error
        // (no extra allocation).
        let err: InvalidVersion = Version::try_from("nope".to_owned()).unwrap_err();
        assert_eq!(err.0, "nope");
    }

    #[test]
    fn test_version_parse_programmatically() {
        use std::str::FromStr;
        // FromStr accepts schema-conformant patch/prerelease values
        // without going through Serde.
        assert_eq!(
            Version::from_str("3.0.99").unwrap(),
            Version("3.0.99".to_owned())
        );
        assert_eq!(
            Version::from_str("3.0.0-rc1").unwrap(),
            Version("3.0.0-rc1".to_owned())
        );
        // Bare `3.0` short alias normalises to `3.0.4`.
        assert_eq!(Version::from_str("3.0").unwrap(), Version::V3_0_4());
        // TryFrom<&str> and TryFrom<String> agree.
        assert_eq!(
            <Version as TryFrom<&str>>::try_from("3.0.7").unwrap(),
            Version("3.0.7".to_owned())
        );
        assert_eq!(
            <Version as TryFrom<String>>::try_from("3.0.7".to_owned()).unwrap(),
            Version("3.0.7".to_owned())
        );
        // Garbage rejects with a typed error carrying the offending input.
        let err = Version::from_str("foo").unwrap_err();
        assert_eq!(err, InvalidVersion("foo".to_owned()));
        assert!(
            err.to_string().contains("3\\.0\\.\\d+(-.+)?$"),
            "error message echoes the schema regex: {err}"
        );
    }

    #[test]
    fn test_define_schema() {
        use crate::v3_0::schema::{SingleSchema, StringSchema};
        let mut spec = Spec::default();
        let pet_ref = spec
            .define_schema("Pet", SingleSchema::from(StringSchema::default()))
            .expect("valid name");

        match pet_ref {
            RefOr::Ref(r) => assert_eq!(r.reference, "#/components/schemas/Pet"),
            _ => panic!("expected Ref"),
        }
        assert!(spec.components.is_some());
        assert!(
            spec.components
                .as_ref()
                .unwrap()
                .schemas
                .as_ref()
                .unwrap()
                .contains_key("Pet")
        );
    }

    #[test]
    fn test_define_replaces_existing() {
        use crate::v3_0::schema::{SingleSchema, StringSchema};
        let mut spec = Spec::default();
        spec.define_schema("Pet", SingleSchema::from(StringSchema::default()))
            .unwrap();
        spec.define_schema(
            "Pet",
            SingleSchema::from(StringSchema {
                title: Some("Pet".into()),
                ..Default::default()
            }),
        )
        .unwrap();

        let schemas = spec.components.unwrap().schemas.unwrap();
        assert_eq!(schemas.len(), 1);
        let pet = schemas.get("Pet").unwrap();
        match pet {
            RefOr::Item(Schema::Single(s)) => match s.as_ref() {
                SingleSchema::String(s) => assert_eq!(s.title.as_deref(), Some("Pet")),
                _ => panic!("expected String schema"),
            },
            _ => panic!("expected inline schema"),
        }
    }

    #[test]
    fn test_define_rejects_invalid_name() {
        use crate::v3_0::schema::{SingleSchema, StringSchema};
        let mut spec = Spec::default();
        // Spaces, slashes, and other characters break `$ref` URI fragments;
        // surface the failure at the `define_*` site, not in a later `validate()`.
        let err = spec
            .define_schema("My Pet", SingleSchema::from(StringSchema::default()))
            .unwrap_err();
        assert_eq!(err.name, "My Pet");
        // No partial state must leak in on failure.
        assert!(
            spec.components.is_none(),
            "name validation must run before mutation"
        );
    }

    #[test]
    fn all_define_helpers_insert_and_return_ref() {
        use crate::v3_0::callback::Callback;
        use crate::v3_0::example::Example;
        use crate::v3_0::header::Header;
        use crate::v3_0::link::Link;
        use crate::v3_0::parameter::{InQuery, Parameter};
        use crate::v3_0::request_body::RequestBody;
        use crate::v3_0::response::Response;
        use crate::v3_0::security_scheme::{HttpScheme, HttpSecurityScheme, SecurityScheme};

        let mut spec = Spec::default();

        let r = spec.define_response("Ok", Response::default()).unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/responses/Ok"));

        let r = spec
            .define_parameter(
                "Q",
                Parameter::Query(Box::new(InQuery {
                    name: "q".into(),
                    description: None,
                    required: None,
                    deprecated: None,
                    allow_empty_value: None,
                    style: None,
                    explode: None,
                    allow_reserved: None,
                    schema: None,
                    example: None,
                    examples: None,
                    content: None,
                    extensions: None,
                })),
            )
            .unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/parameters/Q"));

        let r = spec.define_example("Ex", Example::default()).unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/examples/Ex"));

        let r = spec
            .define_request_body("RB", RequestBody::default())
            .unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/requestBodies/RB"));

        let r = spec.define_header("H", Header::default()).unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/headers/H"));

        let r = spec
            .define_security_scheme(
                "S",
                SecurityScheme::HTTP(Box::new(HttpSecurityScheme {
                    scheme: HttpScheme::Basic,
                    bearer_format: None,
                    description: None,
                    extensions: None,
                })),
            )
            .unwrap();
        assert!(
            matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/securitySchemes/S")
        );

        let r = spec.define_link("L", Link::default()).unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/links/L"));

        let r = spec.define_callback("CB", Callback::default()).unwrap();
        assert!(matches!(r, RefOr::Ref(ref rr) if rr.reference == "#/components/callbacks/CB"));

        // All inserts ended up under the same Components object.
        let comp = spec.components.as_ref().unwrap();
        assert!(comp.responses.as_ref().unwrap().contains_key("Ok"));
        assert!(comp.parameters.as_ref().unwrap().contains_key("Q"));
        assert!(comp.examples.as_ref().unwrap().contains_key("Ex"));
        assert!(comp.request_bodies.as_ref().unwrap().contains_key("RB"));
        assert!(comp.headers.as_ref().unwrap().contains_key("H"));
        assert!(comp.security_schemes.as_ref().unwrap().contains_key("S"));
        assert!(comp.links.as_ref().unwrap().contains_key("L"));
        assert!(comp.callbacks.as_ref().unwrap().contains_key("CB"));
    }

    #[test]
    fn define_helpers_reject_invalid_names() {
        use crate::v3_0::callback::Callback;
        use crate::v3_0::example::Example;
        use crate::v3_0::header::Header;
        use crate::v3_0::link::Link;
        use crate::v3_0::request_body::RequestBody;
        use crate::v3_0::response::Response;
        use crate::v3_0::security_scheme::{HttpScheme, HttpSecurityScheme, SecurityScheme};

        let mut spec = Spec::default();
        // Use a name with an invalid character that the validator rejects.
        let bad = "x y";
        assert!(spec.define_response(bad, Response::default()).is_err());
        assert!(spec.define_example(bad, Example::default()).is_err());
        assert!(
            spec.define_request_body(bad, RequestBody::default())
                .is_err()
        );
        assert!(spec.define_header(bad, Header::default()).is_err());
        assert!(
            spec.define_security_scheme(
                bad,
                SecurityScheme::HTTP(Box::new(HttpSecurityScheme {
                    scheme: HttpScheme::Basic,
                    bearer_format: None,
                    description: None,
                    extensions: None,
                })),
            )
            .is_err()
        );
        assert!(spec.define_link(bad, Link::default()).is_err());
        assert!(spec.define_callback(bad, Callback::default()).is_err());
        // None of the failures left state behind.
        assert!(spec.components.is_none());
    }

    #[test]
    fn resolve_reference_paths_for_each_component_kind() {
        use crate::v3_0::callback::Callback;
        use crate::v3_0::example::Example;
        use crate::v3_0::header::Header;
        use crate::v3_0::link::Link;
        use crate::v3_0::parameter::{InQuery, Parameter};
        use crate::v3_0::request_body::RequestBody;
        use crate::v3_0::response::Response;
        use crate::v3_0::schema::{SingleSchema, StringSchema};
        use crate::v3_0::security_scheme::{HttpScheme, HttpSecurityScheme, SecurityScheme};

        let mut spec = Spec::default();
        spec.define_schema("S", SingleSchema::from(StringSchema::default()))
            .unwrap();
        spec.define_response("R", Response::default()).unwrap();
        spec.define_parameter(
            "P",
            Parameter::Query(Box::new(InQuery {
                name: "q".into(),
                description: None,
                required: None,
                deprecated: None,
                allow_empty_value: None,
                style: None,
                explode: None,
                allow_reserved: None,
                schema: None,
                example: None,
                examples: None,
                content: None,
                extensions: None,
            })),
        )
        .unwrap();
        spec.define_request_body("RB", RequestBody::default())
            .unwrap();
        spec.define_header("H", Header::default()).unwrap();
        spec.define_example("E", Example::default()).unwrap();
        spec.define_callback("CB", Callback::default()).unwrap();
        spec.define_link("L", Link::default()).unwrap();
        spec.define_security_scheme(
            "SS",
            SecurityScheme::HTTP(Box::new(HttpSecurityScheme {
                scheme: HttpScheme::Basic,
                bearer_format: None,
                description: None,
                extensions: None,
            })),
        )
        .unwrap();

        assert!(
            <Spec as ResolveReference<Schema>>::resolve_reference(&spec, "#/components/schemas/S")
                .is_some()
        );
        assert!(
            <Spec as ResolveReference<Response>>::resolve_reference(
                &spec,
                "#/components/responses/R"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Parameter>>::resolve_reference(
                &spec,
                "#/components/parameters/P"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<RequestBody>>::resolve_reference(
                &spec,
                "#/components/requestBodies/RB"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Header>>::resolve_reference(&spec, "#/components/headers/H")
                .is_some()
        );
        assert!(
            <Spec as ResolveReference<Example>>::resolve_reference(
                &spec,
                "#/components/examples/E"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Callback>>::resolve_reference(
                &spec,
                "#/components/callbacks/CB"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Link>>::resolve_reference(&spec, "#/components/links/L")
                .is_some()
        );
        assert!(
            <Spec as ResolveReference<SecurityScheme>>::resolve_reference(
                &spec,
                "#/components/securitySchemes/SS"
            )
            .is_some()
        );

        // tags resolver finds tags by name.
        let spec = Spec {
            tags: Some(vec![Tag {
                name: "pets".into(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        assert!(<Spec as ResolveReference<Tag>>::resolve_reference(&spec, "#/tags/pets").is_some());
        assert!(
            <Spec as ResolveReference<Tag>>::resolve_reference(&spec, "#/tags/missing").is_none()
        );
    }

    #[test]
    fn component_reference_alias_chain_resolves() {
        use crate::v3_0::components::Components;
        use crate::v3_0::schema::{SingleSchema, StringSchema};

        let mut schemas = BTreeMap::new();
        schemas.insert(
            "AliasA".to_owned(),
            RefOr::new_ref("#/components/schemas/AliasB"),
        );
        schemas.insert(
            "AliasB".to_owned(),
            RefOr::new_ref("#/components/schemas/Target"),
        );
        schemas.insert(
            "Target".to_owned(),
            RefOr::new_item(SingleSchema::from(StringSchema::default()).into()),
        );
        let spec = Spec {
            components: Some(Components {
                schemas: Some(schemas),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(
            <Spec as ResolveReference<Schema>>::resolve_reference(
                &spec,
                "#/components/schemas/AliasA"
            )
            .is_some()
        );
    }

    #[test]
    fn component_reference_alias_cycle_does_not_recurse_forever() {
        use crate::v3_0::components::Components;
        use crate::validation::Context;

        let mut schemas = BTreeMap::new();
        schemas.insert(
            "AliasA".to_owned(),
            RefOr::new_ref("#/components/schemas/AliasB"),
        );
        schemas.insert(
            "AliasB".to_owned(),
            RefOr::new_ref("#/components/schemas/AliasA"),
        );
        let spec = Spec {
            components: Some(Components {
                schemas: Some(schemas),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(
            <Spec as ResolveReference<Schema>>::resolve_reference(
                &spec,
                "#/components/schemas/AliasA"
            )
            .is_none()
        );

        let mut ctx = Context::new(&spec, Options::new());
        RefOr::<Schema>::new_ref("#/components/schemas/AliasA")
            .validate_with_context(&mut ctx, "#.schema".to_owned());
        assert!(
            ctx.errors.mentions("not found"),
            "cycle should be reported as an unresolved ref, not recurse: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn version_display_all_variants() {
        assert_eq!(Version::V3_0_0().to_string(), "3.0.0");
        assert_eq!(Version::V3_0_1().to_string(), "3.0.1");
        assert_eq!(Version::V3_0_2().to_string(), "3.0.2");
        assert_eq!(Version::V3_0_3().to_string(), "3.0.3");
        assert_eq!(Version::V3_0_4().to_string(), "3.0.4");
    }

    #[test]
    fn full_spec_validate_drives_path_template_uniqueness() {
        use crate::v3_0::path_item::Paths;
        use crate::v3_0::response::{Response, Responses};

        let mut paths = Paths::default();
        let make_op = || crate::v3_0::operation::Operation {
            responses: Responses {
                default: Some(RefOr::new_item(Response {
                    description: "ok".into(),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ops_a: BTreeMap<String, crate::v3_0::operation::Operation> = BTreeMap::new();
        ops_a.insert("get".to_owned(), make_op());
        let mut ops_b: BTreeMap<String, crate::v3_0::operation::Operation> = BTreeMap::new();
        ops_b.insert("get".to_owned(), make_op());
        paths.paths.insert(
            "/pets/{id}".into(),
            crate::v3_0::path_item::PathItem {
                operations: Some(ops_a),
                ..Default::default()
            },
        );
        paths.paths.insert(
            "/pets/{name}".into(),
            crate::v3_0::path_item::PathItem {
                operations: Some(ops_b),
                ..Default::default()
            },
        );
        let spec = Spec {
            info: Info {
                title: "x".into(),
                version: "1".into(),
                ..Default::default()
            },
            paths,
            ..Default::default()
        };
        let err = spec.validate(Options::new(), None).unwrap_err();
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("collapse to the same shape")),
            "expected equivalent-template error: {:?}",
            err.errors
        );
    }

    #[test]
    fn x_tag_groups_round_trip_and_validate() {
        let value = serde_json::json!({
            "openapi": "3.0.4",
            "info": {
                "title": "Pets",
                "version": "1.0.0"
            },
            "paths": {},
            "x-tagGroups": [
                {
                    "name": "Animals",
                    "tags": ["pets"]
                }
            ]
        });
        let spec: Spec = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&spec).unwrap(), value);

        let mut ctx = Context::new(&spec, Options::new());
        spec.x_tag_groups
            .as_ref()
            .unwrap()
            .first()
            .unwrap()
            .validate_with_context(&mut ctx, "#.x-tagGroups[0]".to_owned());
        assert!(ctx.errors.is_empty(), "no errors: {:?}", ctx.errors);

        let mut ctx = Context::new(&spec, Options::new());
        TagGroup::default().validate_with_context(&mut ctx, "#.x-tagGroups[0]".to_owned());
        assert!(
            ctx.errors
                .has_exact("#.x-tagGroups[0].name: must not be empty"),
            "expected name error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn ignore_non_uniq_operation_ids_suppresses_duplicate_error() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {"title": "x", "version": "1"},
            "paths": {
                "/a": {
                    "get": {
                        "operationId": "dup",
                        "responses": {"200": {"description": "ok"}},
                    },
                },
                "/b": {
                    "get": {
                        "operationId": "dup",
                        "responses": {"200": {"description": "ok"}},
                    },
                },
            },
        }))
        .expect("spec must parse");

        let err = spec
            .validate(IGNORE_UNUSED, None)
            .expect_err("duplicate operationId must error by default");
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("`dup` already in use")),
            "expected duplicate diagnostic, got: {:?}",
            err.errors,
        );

        let opts = IGNORE_UNUSED | Options::IgnoreNonUniqOperationIDs;
        let result = spec.validate(opts, None);
        let leftover: Vec<String> = result
            .err()
            .map(|e| e.errors.iter().map(|e| e.to_string()).collect())
            .unwrap_or_default();
        assert!(
            leftover.iter().all(|s| !s.contains("already in use")),
            "IgnoreNonUniqOperationIDs must suppress the duplicate, got: {leftover:?}",
        );
    }

    /// Spec::validate reports an error for paths not starting with `/`.
    #[test]
    fn validate_path_must_start_with_slash() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {"title": "x", "version": "1"},
            "paths": {
                "noslash": {
                    "get": {
                        "responses": {"200": {"description": "ok"}}
                    }
                }
            }
        }))
        .expect("spec must parse");

        let err = spec.validate(IGNORE_UNUSED, None).expect_err("must fail");
        assert!(
            err.errors.iter().any(|e| e.contains("must start with `/`")),
            "expected must-start-with-slash error: {:?}",
            err.errors
        );
    }

    /// Spec::validate runs validate_security_requirements for spec-level security.
    #[test]
    fn validate_spec_level_security_requirement_missing_scheme_errors() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {"title": "x", "version": "1"},
            "paths": {},
            "security": [{"nonexistent": []}]
        }))
        .expect("spec must parse");

        let err = spec.validate(IGNORE_UNUSED, None).expect_err("must fail");
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("nonexistent") || e.contains("securitySchemes")),
            "expected missing scheme error: {:?}",
            err.errors
        );
    }

    /// Validate a spec where a path item has no operations (operations == None).
    /// This exercises the `if let Some(operations)` check (line 780 / false branch).
    #[test]
    fn validate_path_item_without_operations_does_not_panic() {
        // A PathItem with only a $ref and no HTTP methods — `operations` is None.
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {"title": "x", "version": "1"},
            "paths": {
                "/ref-only": {
                    "$ref": "#/paths/~1other",
                    "summary": "just a ref"
                },
                "/other": {
                    "get": {
                        "operationId": "getOther",
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        }))
        .expect("spec must parse");
        // Must not panic even when a path item has no operations.
        let _ = spec.validate(IGNORE_UNUSED, None);
    }

    /// Spec::validate walks x_tag_groups and emits errors for empty names/tags.
    #[test]
    fn validate_x_tag_groups_empty_name_and_tag_errors() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {"title": "x", "version": "1"},
            "paths": {},
            "x-tagGroups": [
                {"name": "", "tags": [""]},
                {"name": "Good", "tags": []}
            ]
        }))
        .expect("spec must parse");

        let err = spec.validate(IGNORE_UNUSED, None).expect_err("must fail");
        assert!(
            err.errors
                .iter()
                .any(|e| e.contains("x-tagGroups") && e.contains("name")),
            "expected empty name error: {:?}",
            err.errors
        );
    }

    #[test]
    fn duplicate_operation_id_in_callbacks_and_url_option_scoping() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": {
                "title": "T",
                "version": "1",
                "license": { "name": "MIT", "url": "" }
            },
            "externalDocs": { "url": "" },
            "paths": {
                "/a": {
                    "post": {
                        "operationId": "dupOp",
                        "callbacks": {
                            "onEvent": {
                                "{$request.body#/cb}": {
                                    "post": {
                                        "operationId": "dupOp",
                                        "responses": { "200": { "description": "ok" } }
                                    }
                                }
                            }
                        },
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            },
            "components": {
                "callbacks": {
                    "unusedCb": {
                        "{$request.body#/u}": {
                            "post": {
                                "operationId": "dupOp",
                                "responses": { "200": { "description": "ok" } }
                            }
                        }
                    }
                }
            }
        }))
        .unwrap();

        let err = spec
            .validate(
                IGNORE_UNUSED | Options::IgnoreEmptyExternalDocumentationUrl,
                None,
            )
            .unwrap_err();
        assert!(
            err.mentions_all(&["callbacks[onEvent]", "dupOp"]),
            "duplicate operationId in inline callback must error: {:?}",
            err.errors
        );
        assert!(
            err.mentions_all(&["components.callbacks[unusedCb]", "dupOp"]),
            "duplicate operationId in component callback must error: {:?}",
            err.errors
        );
        assert!(!err.mentions("externalDocs.url"));
        assert!(err.mentions("info.license.url"));
    }

    #[test]
    fn percent_encoded_and_escaped_component_refs_resolve() {
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.0.4",
            "info": { "title": "T", "version": "1" },
            "paths": {},
            "tags": [{ "name": "pets/dogs 1" }],
            "components": {
                "parameters": {
                    "my param/1~x": {
                        "name": "q",
                        "in": "query",
                        "schema": { "type": "string" }
                    }
                },
                "responses": {
                    "resp 200~ok": { "description": "ok" }
                }
            }
        }))
        .unwrap();

        assert!(
            <Spec as ResolveReference<Parameter>>::resolve_reference(
                &spec,
                "#/components/parameters/my%20param~11~0x"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Response>>::resolve_reference(
                &spec,
                "#/components/responses/resp%20200~0ok"
            )
            .is_some()
        );
        assert!(
            <Spec as ResolveReference<Tag>>::resolve_reference(&spec, "#/tags/pets~1dogs%201")
                .is_some()
        );
        assert!(
            <Spec as ResolveReference<Tag>>::resolve_reference(&spec, "#/tags/pets/dogs 1")
                .is_some()
        );
    }
}
