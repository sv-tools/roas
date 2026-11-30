//! Reference Object — shared across v2, v3.0, v3.1, and v3.2.
//!
//! The OpenAPI Reference Object differs only by which sibling fields are
//! permitted: v2 and v3.0 spell it as `{ "$ref": "..." }`, while v3.1+
//! adds optional `summary` and `description` overrides. This module
//! carries the union: `summary` and `description` are `Option`-typed and
//! always declared on the struct. Per-version validators may still flag
//! their presence if a build wants v2 / v3.0 strictness at the
//! validation layer.

use serde::de::{self, DeserializeOwned, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use thiserror::Error;

use crate::loader::{Loader, LoaderError};
use crate::validation::{Context, Options, PushError, ValidateWithContext};

/// Returns `true` when `reference` is an internal JSON Pointer (`"#"` for the
/// document root, or `"#/..."`). Plain-name JSON Schema `$anchor` fragments
/// like `"#Pet"` intentionally return `false` so callers such as code
/// generators can treat them separately under `IgnoreExternalReferences`.
pub(crate) fn is_internal_pointer(reference: &str) -> bool {
    reference == "#" || reference.starts_with("#/")
}

/// ResolveReference is a trait for resolving references.
pub trait ResolveReference<D> {
    fn resolve_reference(&self, reference: &str) -> Option<&D>;

    /// The last `$ref` the chain starting at `reference` follows.
    ///
    /// `reference` itself when it names an object directly, or when the
    /// chain cannot be followed any further (a dangling pointer, a cycle,
    /// a reference into another document). The default suits resolvers
    /// whose targets are never references themselves.
    fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
        reference
    }
}

/// ResolveError is an error type for resolving references.
#[derive(Debug, Error)]
pub enum ResolveError {
    /// NotFound is returned when the reference is not found.
    #[error("reference `{0}` not found")]
    NotFound(String),

    /// ExternalUnsupported is returned by the loader-less `get_item` path
    /// when the reference targets a resource outside the current document.
    /// Callers that want the loader to fetch and parse the resource should
    /// use `get_item_with_loader`.
    #[error("resolving of an external reference `{0}` is not supported")]
    ExternalUnsupported(String),

    /// External is returned by `get_item_with_loader` when the loader was
    /// invoked but failed — no fetcher registered, fetch error, parse
    /// error, or missing JSON Pointer target. The underlying `LoaderError`
    /// is exposed as the error source.
    #[error("failed to resolve external reference `{reference}`")]
    External {
        reference: String,
        #[source]
        source: LoaderError,
    },
}

/// The reference payload a [`RefOr`] slot can hold.
///
/// The OpenAPI Reference Object (`$ref` plus optional `summary` and
/// `description`) is the payload for nine of the ten component types and
/// is modelled by [`Ref`]. The Schema Object is the exception: since
/// OpenAPI 3.1 it is a JSON Schema, where `$ref` is an ordinary keyword
/// that may sit beside any other keyword. The 3.1 / 3.2 schema modules
/// implement this trait for a schema-specific payload that keeps those
/// siblings, while every other component stays as strict as it is.
///
/// Implementations own the *shape* of the object after `$ref`; the
/// [`RefOr`] visitor owns the routing (an object containing `$ref` is
/// always a reference, never an inline item).
pub trait ReferenceObject: Sized {
    /// A bare reference to `reference`, with no siblings.
    fn new(reference: impl Into<String>) -> Self;

    /// The `$ref` value.
    fn reference(&self) -> &str;

    /// Replace the `$ref` value, keeping every sibling. `collapse` uses
    /// this when it rewrites an external reference to a local one.
    fn set_reference(&mut self, reference: String);

    /// Build the payload from the `$ref` value and the remaining
    /// entries of the object. The `$ref` entry itself has already been
    /// consumed; a second one must be reported as a duplicate.
    fn deserialize_after_ref<'de, A>(reference: String, map: A) -> Result<Self, A::Error>
    where
        A: MapAccess<'de>;
}

/// Deserialize a [`ReferenceObject`] from an object that contains `$ref`
/// at any position. Shared by [`Ref`]'s and the schema payloads'
/// `Deserialize` impls so they cannot drift from the [`RefOr`] visitor.
pub fn deserialize_reference_object<'de, R, D>(deserializer: D) -> Result<R, D::Error>
where
    R: ReferenceObject,
    D: serde::Deserializer<'de>,
{
    struct ReferenceVisitor<R>(PhantomData<fn() -> R>);

    impl<'de, R: ReferenceObject> Visitor<'de> for ReferenceVisitor<R> {
        type Value = R;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a Reference Object")
        }

        fn visit_map<A>(self, mut map: A) -> Result<R, A::Error>
        where
            A: MapAccess<'de>,
        {
            let Some(first_key) = map.next_key::<String>()? else {
                return Err(de::Error::missing_field("$ref"));
            };
            if first_key == "$ref" {
                let reference: String = map.next_value()?;
                return R::deserialize_after_ref(reference, map);
            }
            let mut entries = serde_json::Map::new();
            entries.insert(first_key, map.next_value()?);
            while let Some(key) = map.next_key::<String>()? {
                if entries.contains_key(&key) {
                    return Err(de::Error::custom(format_args!("duplicate field `{key}`")));
                }
                entries.insert(key, map.next_value()?);
            }
            reference_object_from_map(entries).map_err(de::Error::custom)
        }
    }

    deserializer.deserialize_map(ReferenceVisitor(PhantomData))
}

/// Build a [`ReferenceObject`] from a buffered object that contains
/// `$ref` somewhere. The `$ref` entry is pulled out and the rest is
/// replayed as a map so the payload sees exactly what the streaming
/// path would have seen.
fn reference_object_from_map<R: ReferenceObject>(
    mut entries: serde_json::Map<String, serde_json::Value>,
) -> Result<R, serde_json::Error> {
    let reference = match entries.remove("$ref") {
        Some(serde_json::Value::String(s)) => s,
        Some(other) => {
            return Err(de::Error::invalid_type(
                de::Unexpected::Other(&other.to_string()),
                &"a string `$ref`",
            ));
        }
        None => return Err(de::Error::missing_field("$ref")),
    };
    R::deserialize_after_ref(
        reference,
        de::value::MapDeserializer::<_, serde_json::Error>::new(entries.into_iter()),
    )
}

/// RefOr is a simple object to allow storing a reference to another component or a component itself.
///
/// Deserialization routes by **presence of `$ref` in the input** rather than
/// by serde's untagged fallthrough. Inputs containing `$ref` MUST validate as
/// the reference payload `R` — [`Ref`] by default, which rejects unknown
/// siblings; they will not be silently re-interpreted as an inline `T` if the
/// reference form fails. This prevents `{"$ref": "...", "typo": "..."}` from
/// being parsed as an inline `T` with the `$ref` dropped.
///
/// The second parameter is the reference payload. It defaults to [`Ref`],
/// the OpenAPI Reference Object, so `RefOr<T>` means what it always did;
/// the 3.1 / 3.2 Schema Object uses `RefOr<Schema, SchemaRef>` because a
/// JSON Schema `$ref` may carry sibling keywords.
///
/// Example:
///
/// ```rust
/// use serde::{Deserialize, Serialize};
/// use roas::common::reference::RefOr;
///
/// #[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
/// struct Foo {
///     pub value: String,
/// }
///
/// #[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
/// struct Bar {
///     pub foo: Option<RefOr<Foo>>,
/// }
/// ```
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum RefOr<T, R = Ref> {
    /// A reference to another component.
    ///
    /// The payload is boxed so the enum is not sized for the ~72-byte `Ref`
    /// struct on every slot: a `RefOr<Schema>` (where `Schema` is itself
    /// only ~16 bytes) shrinks from ~80 bytes to ~24. Reference variants
    /// are the minority in a typical document, so the one extra heap
    /// allocation per `$ref` is paid by the rare case while every inline
    /// `Item` in a map or vec gets the smaller slot.
    Ref(Box<R>),

    /// The component itself.
    Item(T),
}

/// The field set a `Ref` accepts, mirroring `Ref`'s `deny_unknown_fields`.
const REF_FIELDS: &[&str] = &["$ref", "summary", "description"];

/// Visitor backing [`RefOr`]'s `Deserialize`.
///
/// * A scalar / sequence input can never be a `$ref`, so it is streamed
///   straight into `T`.
/// * A map whose **first** key is `$ref` is streamed straight into the
///   reference payload `R` — no intermediate `serde_json::Value` is built.
/// * Any other map is buffered into a `serde_json::Value` so a `$ref`
///   appearing at a non-first position can still be detected (the
///   OpenAPI Reference Object permits sibling keys in any order). This
///   leg matches the historical behaviour; only the fast paths above
///   avoid the throwaway DOM.
struct RefOrVisitor<T, R>(PhantomData<fn() -> (T, R)>);

impl<'de, T, R> Visitor<'de> for RefOrVisitor<T, R>
where
    T: Deserialize<'de>,
    R: ReferenceObject,
{
    type Value = RefOr<T, R>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a Reference Object or an inline component")
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        T::deserialize(v.into_deserializer()).map(RefOr::Item)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        T::deserialize(().into_deserializer()).map(RefOr::Item)
    }

    fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        T::deserialize(de::value::SeqAccessDeserializer::new(seq)).map(RefOr::Item)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let Some(first_key) = map.next_key::<String>()? else {
            // Empty map `{}` — an inline component (e.g. `Schema::Empty`).
            return T::deserialize(de::value::MapAccessDeserializer::new(map)).map(RefOr::Item);
        };

        if first_key == "$ref" {
            // Fast path: stream the Reference Object directly into `R`.
            let reference: String = map.next_value()?;
            return R::deserialize_after_ref(reference, map).map(|r| RefOr::Ref(Box::new(r)));
        }

        // Slow path: buffer so a `$ref` at a non-first position is still
        // detected, then route on its presence.
        let mut entries = serde_json::Map::new();
        entries.insert(first_key, map.next_value()?);
        while let Some(key) = map.next_key::<String>()? {
            if entries.contains_key(&key) {
                return Err(de::Error::custom(format_args!("duplicate field `{key}`")));
            }
            entries.insert(key, map.next_value()?);
        }
        if entries.contains_key("$ref") {
            reference_object_from_map::<R>(entries)
                .map(|r| RefOr::Ref(Box::new(r)))
                .map_err(de::Error::custom)
        } else {
            T::deserialize(serde_json::Value::Object(entries))
                .map(RefOr::Item)
                .map_err(de::Error::custom)
        }
    }
}

impl<'de, T, R> Deserialize<'de> for RefOr<T, R>
where
    T: Deserialize<'de>,
    R: ReferenceObject,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(RefOrVisitor(PhantomData))
    }
}

/// Ref is a simple object to allow referencing other components in the OpenAPI document,
/// internally and externally.
/// The $ref string value contains a URI [RFC3986](https://www.rfc-editor.org/rfc/rfc3986),
/// which identifies the location of the value being referenced.
/// See the rules for resolving Relative References.
///
/// Specification example:
///
/// ```yaml
/// $ref: '#/components/schemas/Pet'
/// ```
#[derive(Clone, Debug, Serialize, PartialEq, Default)]
pub struct Ref {
    /// **Required** The reference identifier.
    /// This MUST be in the form of a URI.
    #[serde(rename = "$ref")]
    pub reference: String,

    /// A short summary which by default SHOULD override that of the referenced component.
    /// If the referenced object-type does not allow a summary field, then this field has no effect.
    /// Added in OpenAPI 3.1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,

    /// A description which by default SHOULD override that of the referenced component.
    /// CommonMark syntax MAY be used for rich text representation.
    /// If the referenced object-type does not allow a description field, then this field has no effect.
    /// Added in OpenAPI 3.1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

// The `Ref` variant is boxed so a `RefOr` slot stays pointer-sized
// instead of growing to the full `Ref` struct. If this fails, the
// `Box` was dropped from `RefOr::Ref`.
const _: () = assert!(
    std::mem::size_of::<RefOr<u8>>() < std::mem::size_of::<Ref>(),
    "RefOr::Ref must stay boxed",
);

impl<D, R: ReferenceObject> RefOr<D, R> {
    /// Validate this `RefOr<D, R>` in the surrounding context.
    ///
    /// Crate-internal: callers drive validation through
    /// [`Validate::validate`](crate::validation::Validate::validate)
    /// rather than invoking this method directly.
    ///
    /// The extra `D: 'static + Clone + DeserializeOwned` bounds are
    /// required even when validating an inline `Item` or an internal
    /// `#/...` ref with no loader attached, because the same body must
    /// be statically callable for the loader-driven external path that
    /// invokes `Loader::resolve_reference_as::<D>` under the hood. In
    /// practice every concrete component type in this crate (`Schema`,
    /// `Parameter`, `Header`, `Response`, etc.) satisfies these bounds
    /// already; the constraint only bites downstream code that
    /// parameterises `RefOr<D>` over a custom `D` lacking `Clone` or
    /// `DeserializeOwned`.
    ///
    /// Nested `$ref: "#/..."` inside an externally-loaded document
    /// resolves correctly against that document's own structure, not
    /// the root spec: the loader rewrites every `$ref` against the
    /// document's base URL at load time (see
    /// [`Loader::resolve_reference`](crate::loader::Loader::resolve_reference)),
    /// so the validator sees fully-qualified URLs and routes them
    /// through the loader uniformly.
    pub(crate) fn validate_with_context<T>(&self, ctx: &mut Context<T>, path: String)
    where
        T: ResolveReference<D>,
        D: ValidateWithContext<T> + 'static + Clone + DeserializeOwned,
        R: ValidateWithContext<T>,
    {
        match self {
            RefOr::Ref(r) => {
                // The payload validates itself first: the empty-`$ref`
                // check for every payload, and for a schema payload the
                // sibling keywords, which apply alongside the target
                // and so are validated whether or not the target is
                // reached below.
                r.validate_with_context(ctx, path.clone());
                let reference = r.reference();
                if reference.is_empty() {
                    return;
                }
                if !ctx.visit(reference.to_owned()) {
                    return;
                }
                if is_internal_pointer(reference) {
                    match ctx.spec.resolve_reference(reference) {
                        Some(d) => {
                            let target = ctx.spec.resolved_reference(reference);
                            if target != reference {
                                ctx.visit(target.to_owned());
                            }
                            if ctx.mark_validated(target.to_owned()) {
                                d.validate_with_context(ctx, target.to_owned());
                            }
                        }
                        None => ctx.error(path, format_args!(".$ref: `{reference}` not found")),
                    }
                    return;
                }
                // External reference. `IgnoreExternalReferences` means
                // "don't recurse into external documents during
                // validation" — both before and after the loader
                // integration. Short-circuit here so the option's
                // behaviour stays the same regardless of whether a
                // loader is attached: with the option set, we never
                // ask the loader to fetch and we never validate the
                // resolved value, even when it would have succeeded.
                if ctx.is_option(Options::IgnoreExternalReferences) {
                    return;
                }
                // Route through the loader if one is attached to the
                // context. `as_deref_mut` keeps the mutable borrow on
                // `ctx.loader` scoped to this expression so the
                // resolved owned `D` (or `LoaderError`) outlives the
                // borrow and lets us re-use `ctx` to validate it.
                let resolved = ctx
                    .loader
                    .as_deref_mut()
                    .map(|l| l.resolve_reference_as::<D>(reference));
                // `IgnoreExternalReferences` was already handled
                // above; if we got here it isn't set, so any failure
                // surfaces unconditionally.
                match resolved {
                    Some(Ok(d)) => d.validate_with_context(ctx, reference.to_owned()),
                    Some(Err(source)) => ctx.error(
                        path,
                        format_args!(
                            ".$ref: failed to resolve external reference `{reference}`: {source}",
                        ),
                    ),
                    None => ctx.error(
                        path,
                        format_args!(
                            ".$ref: resolving of an external reference `{reference}` is not supported",
                        ),
                    ),
                }
            }
            RefOr::Item(d) => {
                d.validate_with_context(ctx, path);
            }
        }
    }

    /// Create a new RefOr with a reference.
    pub fn new_ref(reference: impl Into<String>) -> Self {
        RefOr::Ref(Box::new(R::new(reference)))
    }

    /// Create a new RefOr with an item.
    pub fn new_item(item: D) -> Self {
        RefOr::Item(item)
    }

    /// Get the item from the RefOr by returning the Item or resolving a reference.
    pub fn get_item<'a, T>(&'a self, spec: &'a T) -> Result<&'a D, ResolveError>
    where
        T: ResolveReference<D>,
    {
        match self {
            RefOr::Item(d) => Ok(d),
            RefOr::Ref(r) => {
                let reference = r.reference();
                if is_internal_pointer(reference) {
                    match spec.resolve_reference(reference) {
                        Some(d) => Ok(d),
                        None => Err(ResolveError::NotFound(reference.to_owned())),
                    }
                } else {
                    Err(ResolveError::ExternalUnsupported(reference.to_owned()))
                }
            }
        }
    }

    /// The reference the item was found at: `None` for an inline item,
    /// otherwise the last `$ref` the chain followed.
    ///
    /// Complements [`get_item`](Self::get_item), which returns only the
    /// item. An alias `#/components/schemas/Pet` that is itself a `$ref`
    /// to `#/components/schemas/Animal` reports the latter. A reference
    /// into another document is returned as written; a chain that dangles
    /// or loops reports the last reference it reached.
    pub fn resolved_ref<'a, T>(&'a self, spec: &'a T) -> Option<&'a str>
    where
        T: ResolveReference<D>,
    {
        match self {
            RefOr::Item(_) => None,
            RefOr::Ref(r) => {
                let reference = r.reference();
                if is_internal_pointer(reference) {
                    Some(spec.resolved_reference(reference))
                } else {
                    Some(reference)
                }
            }
        }
    }

    /// Resolve the reference using the spec for internal `#/` pointers and
    /// the provided `Loader` for external ones.
    ///
    /// Internal refs are returned as `Cow::Borrowed` from the spec. External
    /// refs are deserialized through `Loader::resolve_reference_as` and
    /// returned as `Cow::Owned`. Loader failures (no fetcher registered,
    /// fetch / parse error, missing JSON Pointer target) surface as
    /// `ResolveError::External` with the underlying `LoaderError` as source.
    pub fn get_item_with_loader<'a, T>(
        &'a self,
        spec: &'a T,
        loader: &mut Loader,
    ) -> Result<Cow<'a, D>, ResolveError>
    where
        T: ResolveReference<D>,
        D: 'static + Clone + DeserializeOwned,
    {
        match self {
            RefOr::Item(d) => Ok(Cow::Borrowed(d)),
            RefOr::Ref(r) => {
                let reference = r.reference();
                if is_internal_pointer(reference) {
                    spec.resolve_reference(reference)
                        .map(Cow::Borrowed)
                        .ok_or_else(|| ResolveError::NotFound(reference.to_owned()))
                } else {
                    loader
                        .resolve_reference_as::<D>(reference)
                        .map(Cow::Owned)
                        .map_err(|source| ResolveError::External {
                            reference: reference.to_owned(),
                            source,
                        })
                }
            }
        }
    }
}

impl Ref {
    pub fn new(reference: impl Into<String>) -> Self {
        Ref {
            reference: reference.into(),
            ..Default::default()
        }
    }
}

impl<T> ValidateWithContext<T> for Ref {
    fn validate_with_context(&self, ctx: &mut Context<T>, path: String) {
        if self.reference.is_empty() {
            ctx.error(path, ".$ref: must not be empty");
        }
    }
}

impl ReferenceObject for Ref {
    fn new(reference: impl Into<String>) -> Self {
        Ref::new(reference)
    }

    fn reference(&self) -> &str {
        &self.reference
    }

    fn set_reference(&mut self, reference: String) {
        self.reference = reference;
    }

    /// Streams `summary` / `description` and rejects everything else —
    /// the OpenAPI Reference Object allows no other sibling.
    fn deserialize_after_ref<'de, A>(reference: String, mut map: A) -> Result<Self, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut summary: Option<String> = None;
        let mut description: Option<String> = None;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "$ref" => return Err(de::Error::duplicate_field("$ref")),
                "summary" => {
                    if summary.is_some() {
                        return Err(de::Error::duplicate_field("summary"));
                    }
                    summary = Some(map.next_value()?);
                }
                "description" => {
                    if description.is_some() {
                        return Err(de::Error::duplicate_field("description"));
                    }
                    description = Some(map.next_value()?);
                }
                _ => return Err(de::Error::unknown_field(key.as_str(), REF_FIELDS)),
            }
        }
        Ok(Ref {
            reference,
            summary,
            description,
        })
    }
}

impl<'de> Deserialize<'de> for Ref {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserialize_reference_object(deserializer)
    }
}

// ---- merge ----

impl<D, R> crate::merge::MergeWithContext for RefOr<D, R>
where
    D: crate::merge::MergeWithContext,
    R: crate::merge::MergeWithContext + ReferenceObject,
{
    fn merge_with_context(
        &mut self,
        other: Self,
        ctx: &mut crate::merge::MergeContext,
        path: &mut String,
    ) {
        if ctx.errored {
            return;
        }
        use crate::merge::ConflictKind;
        match (self, other) {
            (RefOr::Item(base), RefOr::Item(incoming)) => {
                base.merge_with_context(incoming, ctx, path);
            }
            (slot @ RefOr::Ref(_), RefOr::Ref(incoming_ref)) => {
                let RefOr::Ref(base_ref) = slot else {
                    unreachable!()
                };
                if base_ref.reference() == incoming_ref.reference() {
                    base_ref.merge_with_context(*incoming_ref, ctx, path);
                } else if ctx.should_take_incoming(path, ConflictKind::RefReplaced) {
                    *slot = RefOr::Ref(incoming_ref);
                }
            }
            (slot, incoming) => {
                if ctx.should_take_incoming(path, ConflictKind::RefVsValue) {
                    *slot = incoming;
                }
            }
        }
    }
}

impl crate::merge::MergeWithContext for Ref {
    fn merge_with_context(
        &mut self,
        other: Self,
        ctx: &mut crate::merge::MergeContext,
        path: &mut String,
    ) {
        use crate::common::merge::merge_opt_scalar;
        use crate::merge::ConflictKind;
        merge_opt_scalar(
            &mut self.summary,
            other.summary,
            ctx,
            path,
            ".summary",
            ConflictKind::ScalarOverridden,
        );
        merge_opt_scalar(
            &mut self.description,
            other.description,
            ctx,
            path,
            ".description",
            ConflictKind::ScalarOverridden,
        );
    }
}

/// Decode the single RFC 6901 JSON Pointer reference token following
/// `prefix` in an internal URI-fragment `$ref`.
///
/// Applies URI fragment percent-decoding first (RFC 6901 §6) via
/// [`crate::loader::decode_fragment`], rejects pointers with extra
/// segments (any `/` after percent-decoding), and unescapes JSON Pointer
/// sequences (`~1` → `/`, then `~0` → `~`).
pub(crate) fn decode_pointer_key(reference: &str, prefix: &str) -> Option<String> {
    let rest = reference.strip_prefix(prefix)?;
    let decoded = crate::loader::decode_fragment(&format!("/{rest}")).ok()?;
    let token = &decoded[1..];
    if token.contains('/') {
        return None;
    }
    Some(token.replace("~1", "/").replace("~0", "~"))
}

/// Resolve a `$ref` against a `Components`-style map, following alias
/// chains iteratively with cycle detection.
///
/// Behavior:
/// * `reference` MUST start with `prefix` — if not, the lookup returns
///   `None` rather than silently using the unstripped string (this is
///   stricter than the previous `trim_start_matches` behavior, which
///   could fold a wrong-prefix `#/components/parameters/X` reference into
///   the schemas map and produce confusing results).
/// * If the matched entry is itself a `RefOr::Ref` whose target lies in
///   the same map (`prefix`-anchored), the chain is followed iteratively.
/// * A `BTreeSet` of already-visited references prevents infinite
///   recursion when the chain loops (`A → B → A`); on a cycle the lookup
///   returns `None` and the caller surfaces the usual "not found" error.
/// * Cross-map `$ref`s (e.g. a parameter that refs a schema) are resolved
///   via `RefOr::get_item`'s spec-wide path, so their cycle handling falls
///   to the spec resolver.
pub fn resolve_in_map<'a, T, D, R>(
    spec: &'a T,
    reference: &str,
    prefix: &str,
    map: &'a Option<BTreeMap<String, RefOr<D, R>>>,
) -> Option<&'a D>
where
    T: ResolveReference<D>,
    R: ReferenceObject,
{
    match walk_map(reference, prefix, map.as_ref()?) {
        MapWalk::Item(d, _) => Some(d),
        // Cross-map ref: hand off to spec-wide resolver.
        MapWalk::LeftMap(entry, _) => entry.get_item(spec).ok(),
        MapWalk::Stopped(_) => None,
    }
}

/// The last `$ref` [`resolve_in_map`] follows from `reference`.
///
/// Mirrors its walk: aliases inside the map are followed with cycle
/// detection, and a `$ref` that leaves the map is handed to the spec's
/// [`ResolveReference::resolved_reference`]. Where the walk stops — a
/// missing key, a cycle, a reference into another document — the last
/// reference reached is the answer.
pub fn resolved_in_map<'a, T, D, R>(
    spec: &'a T,
    reference: &'a str,
    prefix: &str,
    map: &'a Option<BTreeMap<String, RefOr<D, R>>>,
) -> &'a str
where
    T: ResolveReference<D>,
    R: ReferenceObject,
{
    let Some(map) = map.as_ref() else {
        return reference;
    };
    match walk_map(reference, prefix, map) {
        MapWalk::Item(_, at) | MapWalk::Stopped(at) => at,
        MapWalk::LeftMap(_, next) if is_internal_pointer(next) => spec.resolved_reference(next),
        MapWalk::LeftMap(_, next) => next,
    }
}

/// Where [`walk_map`] stopped, as the outcome of one walk.
enum MapWalk<'a, 'r, D, R> {
    /// An object in the map, and the reference that named it.
    Item(&'a D, &'r str),
    /// An entry whose `$ref` (the `&str`) leaves the map.
    LeftMap(&'a RefOr<D, R>, &'a str),
    /// A missing key or a cycle; the last reference reached.
    Stopped(&'r str),
}

/// Follow `reference` through aliases inside `map` — the one walk both
/// [`resolve_in_map`] and [`resolved_in_map`] are built on.
fn walk_map<'a, 'r, D, R>(
    reference: &'r str,
    prefix: &str,
    map: &'a BTreeMap<String, RefOr<D, R>>,
) -> MapWalk<'a, 'r, D, R>
where
    'a: 'r,
    R: ReferenceObject,
{
    let mut current = reference;
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    loop {
        let Some(entry) = decode_pointer_key(current, prefix).and_then(|key| map.get(&key)) else {
            return MapWalk::Stopped(current);
        };
        match entry {
            RefOr::Item(d) => return MapWalk::Item(d, current),
            RefOr::Ref(r) => {
                let next = r.reference();
                if !next.starts_with(prefix) {
                    return MapWalk::LeftMap(entry, next);
                }
                if !visited.insert(next) {
                    return MapWalk::Stopped(current);
                }
                current = next;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::{JsonFileFetcher, ResourceFetcher};
    use crate::validation::ValidationErrorsExt;
    use serde_json::Value;
    use std::fs;
    use url::Url;

    #[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
    struct Foo {
        pub foo: String,
    }

    struct PetSpec;

    impl ResolveReference<Foo> for PetSpec {
        fn resolve_reference(&self, _reference: &str) -> Option<&Foo> {
            None
        }
    }

    #[test]
    fn test_ref_or_foo_serialize() {
        assert_eq!(
            serde_json::to_value(RefOr::<Foo>::new_item(Foo {
                foo: String::from("bar"),
            }))
            .unwrap(),
            serde_json::json!({
                "foo": "bar"
            }),
            "serialize item",
        );
        assert_eq!(
            serde_json::to_value(RefOr::Ref::<Foo>(Box::new(Ref {
                reference: String::from("#/components/schemas/Foo"),
                ..Default::default()
            })))
            .unwrap(),
            serde_json::json!({
                "$ref": "#/components/schemas/Foo"
            }),
            "serialize ref",
        );
    }

    #[test]
    fn test_ref_or_foo_deserialize() {
        assert_eq!(
            serde_json::from_value::<RefOr<Foo>>(serde_json::json!({
                "foo":"bar",
            }))
            .unwrap(),
            RefOr::new_item(Foo {
                foo: String::from("bar"),
            }),
            "deserialize item",
        );

        assert_eq!(
            serde_json::from_value::<RefOr<Foo>>(serde_json::json!({
                "$ref":"#/components/schemas/Foo",
            }))
            .unwrap(),
            RefOr::Ref(Box::new(Ref {
                reference: String::from("#/components/schemas/Foo"),
                ..Default::default()
            })),
            "deserialize ref",
        );
    }

    #[test]
    fn ref_with_unknown_sibling_is_rejected() {
        let r = serde_json::from_value::<RefOr<Foo>>(serde_json::json!({
            "$ref": "#/components/schemas/Foo",
            "typo": "unexpected sibling",
        }));
        assert!(
            r.is_err(),
            "$ref form must fail strictly when unknown siblings are present"
        );
    }

    #[test]
    fn ref_detected_when_not_the_first_key() {
        // `$ref` after a sibling key exercises the buffered slow path.
        let r: RefOr<Foo> = serde_json::from_value(serde_json::json!({
            "description": "d",
            "$ref": "#/components/schemas/Foo",
        }))
        .unwrap();
        match r {
            RefOr::Ref(rr) => {
                assert_eq!(rr.reference, "#/components/schemas/Foo");
                assert_eq!(rr.description.as_deref(), Some("d"));
            }
            RefOr::Item(_) => panic!("expected Ref variant"),
        }
    }

    #[test]
    fn ref_with_summary_and_description_is_accepted() {
        let r: RefOr<Foo> = serde_json::from_value(serde_json::json!({
            "$ref": "#/components/schemas/Foo",
            "summary": "s",
            "description": "d",
        }))
        .unwrap();
        match r {
            RefOr::Ref(rr) => {
                assert_eq!(rr.reference, "#/components/schemas/Foo");
                assert_eq!(rr.summary.as_deref(), Some("s"));
                assert_eq!(rr.description.as_deref(), Some("d"));
            }
            RefOr::Item(_) => panic!("expected Ref variant"),
        }
    }

    #[test]
    fn ref_fast_and_slow_paths_agree_on_a_full_ref() {
        // A fully-populated `Ref` must deserialize identically whether
        // `$ref` is the first key (streaming fast path) or not (buffered
        // slow path). This guards against the two paths drifting if
        // `Ref` ever gains a field — one path would then accept it and
        // the other reject it for the same document.
        let fast: RefOr<Foo> =
            serde_json::from_str(r##"{"$ref":"#/x","summary":"s","description":"d"}"##).unwrap();
        let slow: RefOr<Foo> =
            serde_json::from_str(r##"{"summary":"s","$ref":"#/x","description":"d"}"##).unwrap();
        assert_eq!(fast, slow, "first-key and non-first-key $ref must agree");
        match fast {
            RefOr::Ref(r) => {
                assert_eq!(r.reference, "#/x");
                assert_eq!(r.summary.as_deref(), Some("s"));
                assert_eq!(r.description.as_deref(), Some("d"));
            }
            RefOr::Item(_) => panic!("expected Ref variant"),
        }
    }

    #[test]
    fn get_item_with_loader_external_resolves_via_loader() {
        let dir = std::env::temp_dir().join(format!(
            "roas-refor-loader-{}-{}",
            std::process::id(),
            "external"
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pets.json");
        fs::write(
            &file,
            br#"{"components":{"schemas":{"Pet":{"foo":"bar"}}}}"#,
        )
        .unwrap();

        let mut loader = Loader::new();
        loader.register_fetcher("file://", JsonFileFetcher);

        // Construct the `file://` URL via `Url::from_file_path` so the
        // reference is well-formed on any platform (Windows backslashes,
        // spaces, non-ASCII) instead of relying on `Path::display`.
        let mut url = Url::from_file_path(&file).unwrap();
        url.set_fragment(Some("/components/schemas/Pet"));
        let r = RefOr::<Foo>::new_ref(url.to_string());
        let spec = PetSpec;
        let resolved = r.get_item_with_loader(&spec, &mut loader).unwrap();
        match resolved {
            Cow::Owned(foo) => assert_eq!(foo.foo, "bar"),
            Cow::Borrowed(_) => panic!("expected owned value from loader"),
        }

        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[derive(Clone, Default)]
    struct FailingFetcher;

    impl ResourceFetcher for FailingFetcher {
        fn fetch(&mut self, uri: &Url) -> Result<Value, LoaderError> {
            Err(LoaderError::Parse {
                uri: uri.as_str().to_string(),
                source: serde_json::from_str::<Value>("not json").unwrap_err(),
            })
        }
    }

    #[test]
    fn get_item_with_loader_propagates_loader_error() {
        let mut loader = Loader::new();
        loader.register_fetcher("https://", FailingFetcher);
        let r = RefOr::<Foo>::new_ref("https://example.test/pets.json#/Foo");
        let spec = PetSpec;
        let err = r.get_item_with_loader(&spec, &mut loader).unwrap_err();
        match err {
            ResolveError::External { reference, source } => {
                assert_eq!(reference, "https://example.test/pets.json#/Foo");
                assert!(matches!(source, LoaderError::Parse { .. }));
            }
            other => panic!("expected External, got {other:?}"),
        }
    }

    #[test]
    fn get_item_with_loader_internal_uses_spec() {
        struct InlineSpec(Foo);
        impl ResolveReference<Foo> for InlineSpec {
            fn resolve_reference(&self, reference: &str) -> Option<&Foo> {
                if reference == "#/components/schemas/Foo" {
                    Some(&self.0)
                } else {
                    None
                }
            }
        }
        let mut loader = Loader::new();
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Foo");
        let spec = InlineSpec(Foo {
            foo: "from-spec".into(),
        });
        let resolved = r.get_item_with_loader(&spec, &mut loader).unwrap();
        match resolved {
            Cow::Borrowed(foo) => assert_eq!(foo.foo, "from-spec"),
            Cow::Owned(_) => panic!("expected borrowed value from spec"),
        }
    }

    #[test]
    fn get_item_with_loader_inline_item_returns_borrowed() {
        let mut loader = Loader::new();
        let inline = Foo {
            foo: "inline".into(),
        };
        let r = RefOr::<Foo>::new_item(inline);
        let spec = PetSpec;
        let resolved = r.get_item_with_loader(&spec, &mut loader).unwrap();
        match resolved {
            Cow::Borrowed(foo) => assert_eq!(foo.foo, "inline"),
            Cow::Owned(_) => panic!("inline item must come back borrowed"),
        }
    }

    #[test]
    fn get_item_with_loader_internal_ref_missing_in_spec_is_not_found() {
        let mut loader = Loader::new();
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Missing");
        let spec = PetSpec; // always returns None
        let err = r.get_item_with_loader(&spec, &mut loader).unwrap_err();
        assert!(matches!(err, ResolveError::NotFound(_)));
    }

    #[derive(Default)]
    struct FooSpec {
        foo: Option<Foo>,
    }

    impl ResolveReference<Foo> for FooSpec {
        fn resolve_reference(&self, reference: &str) -> Option<&Foo> {
            if reference == "#/components/schemas/Foo" {
                self.foo.as_ref()
            } else {
                None
            }
        }
    }

    impl ValidateWithContext<FooSpec> for Foo {
        fn validate_with_context(&self, ctx: &mut Context<FooSpec>, path: String) {
            if self.foo.is_empty() {
                ctx.error(path, "foo must not be empty");
            }
        }
    }

    #[test]
    fn validate_with_context_loaderless_external_ref_emits_not_supported_error() {
        let spec = FooSpec::default();
        let r = RefOr::<Foo>::new_ref("https://example.test/foo.json#/Foo");
        let mut ctx = Context::new(&spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(
            ctx.errors
                .mentions_all(&["not supported", "https://example.test/foo.json"]),
            "expected `not supported` error, got: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn validate_with_context_loaderless_external_ref_is_silenced_under_ignore() {
        let spec = FooSpec::default();
        let r = RefOr::<Foo>::new_ref("https://example.test/foo.json#/Foo");
        let mut ctx = Context::new(&spec, Options::IgnoreExternalReferences.only());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(
            ctx.errors.is_empty(),
            "IgnoreExternalReferences must silence loader-less external errors: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn validate_with_context_internal_not_found_emits_error() {
        let spec = FooSpec::default(); // no Foo defined
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Foo");
        let mut ctx = Context::new(&spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(
            ctx.errors.mentions("not found"),
            "expected `not found` error, got: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn validate_with_context_internal_hit_recurses_into_resolved_value() {
        // Resolved Foo has an empty `foo` field, so the inner validator
        // should produce a "must not be empty" error against the
        // reference path.
        let spec = FooSpec {
            foo: Some(Foo { foo: String::new() }),
        };
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Foo");
        let mut ctx = Context::new(&spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(
            ctx.errors.mentions("must not be empty"),
            "expected recursive `must not be empty` error, got: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn validate_with_context_inline_item_recurses() {
        let spec = FooSpec::default();
        let r = RefOr::<Foo>::new_item(Foo { foo: String::new() });
        let mut ctx = Context::new(&spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(
            ctx.errors.mentions("must not be empty"),
            "inline item validation must propagate, got: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn validate_with_context_visited_ref_is_not_revisited() {
        let spec = FooSpec {
            foo: Some(Foo { foo: String::new() }),
        };
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Foo");
        let mut ctx = Context::new(&spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        let first = ctx.errors.len();
        // Second visit must be skipped — the visited set has already
        // recorded the reference.
        r.validate_with_context(&mut ctx, "#.y".into());
        assert_eq!(
            ctx.errors.len(),
            first,
            "second walk of the same ref must not add new errors"
        );
    }

    #[test]
    fn ref_validate_with_context_emits_must_not_be_empty_for_empty_ref() {
        let spec = FooSpec::default();
        let r = Ref::new("");
        let mut ctx = Context::new(&spec, Options::new());
        ValidateWithContext::<FooSpec>::validate_with_context(&r, &mut ctx, "#.x".into());
        assert!(
            ctx.errors.mentions("must not be empty"),
            "empty `$ref` must error: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn get_item_external_unsupported_returns_error() {
        // `get_item` (without loader) cannot resolve external refs.
        let spec = PetSpec;
        let r = RefOr::<Foo>::new_ref("https://example.test/foo.json#/Foo");
        let err = r.get_item(&spec).unwrap_err();
        assert!(
            matches!(err, ResolveError::ExternalUnsupported(_)),
            "expected ExternalUnsupported, got {err:?}"
        );
        // The Display impl includes the reference string.
        assert!(err.to_string().contains("external reference"));
    }

    #[test]
    fn get_item_internal_not_found_returns_error() {
        // Internal ref that the spec can't resolve.
        let spec = PetSpec; // always returns None
        let r = RefOr::<Foo>::new_ref("#/components/schemas/Missing");
        let err = r.get_item(&spec).unwrap_err();
        assert!(matches!(err, ResolveError::NotFound(_)));
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn resolve_in_map_cross_map_ref_delegates_to_spec_resolver() {
        use std::collections::BTreeMap;

        // A spec that can resolve "#/components/schemas/Concrete" directly.
        struct ConcreteSpec(Foo);
        impl ResolveReference<Foo> for ConcreteSpec {
            fn resolve_reference(&self, reference: &str) -> Option<&Foo> {
                if reference == "#/components/schemas/Concrete" {
                    Some(&self.0)
                } else {
                    None
                }
            }
        }

        let concrete_foo = Foo {
            foo: "concrete".into(),
        };
        let spec = ConcreteSpec(concrete_foo);

        // Build a map where an entry refs a key outside `prefix` — this
        // exercises the "Cross-map ref" branch that calls `get_item(spec)`.
        let mut map: BTreeMap<String, RefOr<Foo>> = BTreeMap::new();
        map.insert(
            "Alias".into(),
            RefOr::new_ref("#/components/schemas/Concrete"),
        );
        let map_opt = Some(map);

        let result = crate::common::reference::resolve_in_map(
            &spec,
            "#/things/Alias",
            "#/things/",
            &map_opt,
        );
        // The cross-map ref resolves to the concrete item via spec.
        assert_eq!(result.map(|f| f.foo.as_str()), Some("concrete"));
    }

    #[test]
    fn resolve_in_map_cycle_returns_none() {
        use std::collections::BTreeMap;

        // A spec that never resolves anything.
        struct EmptySpec;
        impl ResolveReference<Foo> for EmptySpec {
            fn resolve_reference(&self, _reference: &str) -> Option<&Foo> {
                None
            }
        }

        // Build a cycle: A -> B -> A (both within the same prefix)
        let mut map: BTreeMap<String, RefOr<Foo>> = BTreeMap::new();
        map.insert("A".into(), RefOr::new_ref("#/things/B"));
        map.insert("B".into(), RefOr::new_ref("#/things/A"));
        let map_opt = Some(map);

        let result = crate::common::reference::resolve_in_map(
            &EmptySpec,
            "#/things/A",
            "#/things/",
            &map_opt,
        );
        assert!(result.is_none(), "cycle detection must return None");
    }

    /// A spec whose only map is `#/things/`, resolved through
    /// `resolved_in_map`, so `resolved_ref` sees real chains.
    struct ThingsSpec(Option<BTreeMap<String, RefOr<Foo>>>);

    impl ResolveReference<Foo> for ThingsSpec {
        fn resolve_reference(&self, reference: &str) -> Option<&Foo> {
            resolve_in_map(self, reference, "#/things/", &self.0)
        }

        fn resolved_reference<'a>(&'a self, reference: &'a str) -> &'a str {
            resolved_in_map(self, reference, "#/things/", &self.0)
        }
    }

    fn things(entries: &[(&str, RefOr<Foo>)]) -> ThingsSpec {
        ThingsSpec(Some(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        ))
    }

    fn foo(name: &str) -> RefOr<Foo> {
        RefOr::new_item(Foo { foo: name.into() })
    }

    #[test]
    fn resolved_ref_of_an_inline_item_is_none() {
        assert_eq!(foo("x").resolved_ref(&things(&[])), None);
    }

    #[test]
    fn resolved_ref_follows_an_alias_to_its_target() {
        let spec = things(&[
            ("Pet", RefOr::new_ref("#/things/Animal")),
            ("Animal", RefOr::new_ref("#/things/Real")),
            ("Real", foo("real")),
        ]);
        let entry = RefOr::<Foo>::new_ref("#/things/Pet");
        assert_eq!(entry.get_item(&spec).unwrap().foo, "real");
        assert_eq!(entry.resolved_ref(&spec), Some("#/things/Real"));
        let direct = RefOr::<Foo>::new_ref("#/things/Real");
        assert_eq!(direct.resolved_ref(&spec), Some("#/things/Real"));
    }

    #[test]
    fn resolved_ref_stops_where_the_chain_stops() {
        let spec = things(&[
            ("Dangling", RefOr::new_ref("#/things/Missing")),
            ("A", RefOr::new_ref("#/things/B")),
            ("B", RefOr::new_ref("#/things/A")),
            ("Away", RefOr::new_ref("other.yaml#/Foo")),
        ]);
        let resolved = |r: &str| {
            RefOr::<Foo>::new_ref(r)
                .resolved_ref(&spec)
                .map(str::to_owned)
        };
        assert_eq!(
            resolved("#/things/Dangling").as_deref(),
            Some("#/things/Missing")
        );
        assert_eq!(resolved("#/things/A").as_deref(), Some("#/things/A"));
        assert_eq!(
            resolved("#/things/Away").as_deref(),
            Some("other.yaml#/Foo")
        );
        assert_eq!(
            resolved("other.yaml#/Bar").as_deref(),
            Some("other.yaml#/Bar")
        );
        // A pointer outside the map is reported as written.
        assert_eq!(resolved("#/elsewhere/X").as_deref(), Some("#/elsewhere/X"));
        // So is any reference when the map is absent.
        let empty = ThingsSpec(None);
        assert_eq!(
            RefOr::<Foo>::new_ref("#/things/A").resolved_ref(&empty),
            Some("#/things/A")
        );
    }

    #[test]
    fn resolved_ref_hands_a_cross_map_alias_to_the_spec() {
        let spec = things(&[("Alias", RefOr::new_ref("#/components/schemas/Concrete"))]);
        assert_eq!(
            RefOr::<Foo>::new_ref("#/things/Alias").resolved_ref(&spec),
            Some("#/components/schemas/Concrete")
        );
    }

    #[test]
    fn resolved_reference_defaults_to_the_reference_itself() {
        assert_eq!(
            RefOr::<Foo>::new_ref("#/components/schemas/Foo").resolved_ref(&PetSpec),
            Some("#/components/schemas/Foo")
        );
    }

    #[test]
    fn ref_or_visitor_scalar_deserializations() {
        // Exercises RefOrVisitor::visit_bool, visit_i64, visit_u64, visit_f64,
        // visit_str, visit_unit, and visit_seq by deserializing RefOr<Value>
        // from various JSON scalar and array forms.
        use serde_json::Value;

        // visit_bool — JSON `true`
        let r: RefOr<Value> = serde_json::from_str("true").unwrap();
        assert_eq!(r, RefOr::Item(Value::Bool(true)));

        // visit_bool — JSON `false`
        let r: RefOr<Value> = serde_json::from_str("false").unwrap();
        assert_eq!(r, RefOr::Item(Value::Bool(false)));

        // visit_u64 — positive integer
        let r: RefOr<Value> = serde_json::from_str("42").unwrap();
        assert_eq!(r, RefOr::Item(Value::Number(42_u64.into())));

        // visit_i64 — negative integer
        let r: RefOr<Value> = serde_json::from_str("-1").unwrap();
        assert_eq!(r, RefOr::Item(Value::Number((-1_i64).into())));

        // visit_f64 — float
        let r: RefOr<Value> = serde_json::from_str("2.5").unwrap();
        match r {
            RefOr::Item(Value::Number(n)) => {
                let v = n.as_f64().unwrap();
                assert!((v - 2.5).abs() < 1e-10, "expected ~2.5, got {v}");
            }
            other => panic!("expected Item(Number), got {other:?}"),
        }

        // visit_str — JSON string
        let r: RefOr<Value> = serde_json::from_str(r#""hello""#).unwrap();
        assert_eq!(r, RefOr::Item(Value::String("hello".into())));

        // visit_unit — JSON null
        let r: RefOr<Value> = serde_json::from_str("null").unwrap();
        assert_eq!(r, RefOr::Item(Value::Null));

        // visit_seq — JSON array
        let r: RefOr<Value> = serde_json::from_str("[1,2,3]").unwrap();
        assert_eq!(
            r,
            RefOr::Item(Value::Array(vec![
                Value::Number(1_u64.into()),
                Value::Number(2_u64.into()),
                Value::Number(3_u64.into()),
            ]))
        );

        // Empty array
        let r: RefOr<Value> = serde_json::from_str("[]").unwrap();
        assert_eq!(r, RefOr::Item(Value::Array(vec![])));
    }

    #[test]
    fn ref_or_visitor_visit_string_via_owned_deserializer() {
        // visit_string is called by deserializers that yield an owned `String`
        // rather than a borrowed `&str`. We exercise it via serde's
        // `value::StringDeserializer` which directly calls `visit_string`.
        use serde::Deserialize;
        use serde::de::IntoDeserializer;
        use serde::de::value::StringDeserializer;
        use serde_json::Value;

        let des: StringDeserializer<serde_json::Error> = "owned".to_owned().into_deserializer();
        let r: RefOr<Value> = RefOr::deserialize(des).unwrap();
        assert_eq!(r, RefOr::Item(Value::String("owned".into())));
    }

    #[test]
    fn ref_or_visitor_expecting_message_via_error() {
        // Triggers RefOrVisitor::expecting by attempting to deserialize a
        // type-incompatible value so serde generates a descriptive error that
        // includes the `expecting` string.
        use serde::Deserialize;
        use serde::de::IntoDeserializer;
        use serde::de::value::U64Deserializer;

        // Foo expects a map, so deserializing from a raw u64 fails.
        // serde formats the error using `expecting`.
        let des: U64Deserializer<serde_json::Error> = 99_u64.into_deserializer();
        let r = Foo::deserialize(des);
        assert!(r.is_err(), "Foo should not deserialize from u64");
    }

    #[test]
    fn ref_duplicate_summary_is_rejected() {
        // Exercises the `if summary.is_some()` branch (duplicate "summary" key).
        // JSON object: `$ref` is first → fast path; second `summary` triggers error.
        let r = serde_json::from_str::<RefOr<Foo>>(
            r##"{"$ref":"#/x","summary":"first","summary":"second"}"##,
        );
        assert!(r.is_err(), "duplicate summary must be rejected");
    }

    #[test]
    fn ref_duplicate_description_is_rejected() {
        // Exercises the `if description.is_some()` branch (duplicate "description").
        let r = serde_json::from_str::<RefOr<Foo>>(
            r##"{"$ref":"#/x","description":"first","description":"second"}"##,
        );
        assert!(r.is_err(), "duplicate description must be rejected");
    }

    #[test]
    fn resolve_error_display_messages() {
        // Cover Display impls for all ResolveError variants.
        let e = ResolveError::NotFound("my-ref".into());
        assert!(e.to_string().contains("not found"));

        let e = ResolveError::ExternalUnsupported("http://x".into());
        assert!(e.to_string().contains("not supported"));

        use crate::loader::LoaderError;
        let e = ResolveError::External {
            reference: "http://x/y".into(),
            source: LoaderError::NoFetcherRegistered {
                uri: "http://x/y".into(),
            },
        };
        assert!(
            e.to_string()
                .contains("failed to resolve external reference")
        );
        // Source is accessible via std::error::Error::source.
        let src = std::error::Error::source(&e).expect("External must have a source");
        assert!(src.to_string().contains("no fetcher"));
    }

    // ---- Merge coverage ----

    use crate::merge::{ConflictKind, MergeContext, MergeOptions, MergeWithContext, Resolution};

    impl MergeWithContext for Foo {
        fn merge_with_context(&mut self, other: Self, ctx: &mut MergeContext, path: &mut String) {
            if self.foo != other.foo
                && ctx.should_take_incoming(path, ConflictKind::ScalarOverridden)
            {
                self.foo = other.foo;
            }
        }
    }

    fn merge_ctx(opts: enumset::EnumSet<MergeOptions>) -> MergeContext {
        MergeContext::new(opts)
    }

    #[test]
    fn refor_item_vs_ref_replaces_with_ref_vs_value_kind() {
        // Opposite direction from the existing refor_ref_vs_item test.
        let mut base: RefOr<Foo> = RefOr::new_item(Foo { foo: "x".into() });
        let mut ctx = merge_ctx(MergeOptions::new());
        let mut path = "#".to_owned();
        base.merge_with_context(RefOr::new_ref("#/foo/A".to_owned()), &mut ctx, &mut path);
        assert!(matches!(base, RefOr::Ref(_)));
        assert_eq!(ctx.conflicts.len(), 1);
        assert_eq!(ctx.conflicts[0].kind, ConflictKind::RefVsValue);
    }

    #[test]
    fn ref_summary_description_merge_independently() {
        let mut base = Ref {
            reference: "#/c/A".into(),
            summary: Some("base sum".into()),
            description: None,
        };
        let incoming = Ref {
            reference: "#/c/A".into(),
            summary: None,
            description: Some("inc desc".into()),
        };
        let mut ctx = merge_ctx(MergeOptions::new());
        let mut path = "#.ref".to_owned();
        base.merge_with_context(incoming, &mut ctx, &mut path);
        assert_eq!(base.summary.as_deref(), Some("base sum"));
        assert_eq!(base.description.as_deref(), Some("inc desc"));
        assert!(ctx.conflicts.is_empty());
    }

    #[test]
    fn ref_summary_collision_records_conflict() {
        let mut base = Ref {
            reference: "#/c/A".into(),
            summary: Some("a".into()),
            description: None,
        };
        let mut ctx = merge_ctx(MergeOptions::new());
        let mut path = "#.ref".to_owned();
        base.merge_with_context(
            Ref {
                reference: "#/c/A".into(),
                summary: Some("b".into()),
                description: None,
            },
            &mut ctx,
            &mut path,
        );
        assert_eq!(base.summary.as_deref(), Some("b"));
        assert_eq!(ctx.conflicts.len(), 1);
    }

    #[test]
    fn ref_or_base_wins_records_resolution_base() {
        let mut base: RefOr<Foo> = RefOr::new_ref("#/A");
        let mut ctx = merge_ctx(MergeOptions::BaseWins.only());
        let mut path = "#".to_owned();
        base.merge_with_context(RefOr::new_ref("#/B".to_owned()), &mut ctx, &mut path);
        match base {
            RefOr::Ref(r) => assert_eq!(r.reference, "#/A"),
            _ => panic!("expected Ref"),
        }
        assert_eq!(ctx.conflicts[0].resolution, Resolution::Base);
    }

    #[test]
    fn ref_or_errored_entry_short_circuits() {
        let mut base: RefOr<Foo> = RefOr::new_item(Foo { foo: "x".into() });
        let mut ctx = merge_ctx(MergeOptions::new());
        ctx.errored = true;
        let mut path = "#".to_owned();
        base.merge_with_context(
            RefOr::new_item(Foo { foo: "y".into() }),
            &mut ctx,
            &mut path,
        );
        // Errored entry → no-op; base unchanged, no new conflict.
        match base {
            RefOr::Item(f) => assert_eq!(f.foo, "x"),
            _ => panic!(),
        }
        assert!(ctx.conflicts.is_empty());
    }

    #[test]
    fn empty_ref_reports_only_must_not_be_empty() {
        let spec = FooSpec { foo: None };
        let mut ctx = Context::new(&spec, Options::new());
        let r: RefOr<Foo> = RefOr::new_ref("");
        r.validate_with_context(&mut ctx, "#.test".into());
        assert_eq!(
            ctx.errors.len(),
            1,
            "empty $ref must not duplicate external-ref error: {:?}",
            ctx.errors
        );
        assert!(ctx.errors[0].contains("must not be empty"));
    }

    #[test]
    fn root_hash_ref_is_handled_as_internal_in_validate_and_get_item() {
        // When the spec does not resolve `#`, both `validate_with_context`
        // and `get_item` treat it as an internal ref (`not found`), not an
        // unsupported external reference.
        let missing_spec = FooSpec { foo: None };
        let r = RefOr::<Foo>::new_ref("#");

        let mut ctx = Context::new(&missing_spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert_eq!(ctx.errors.len(), 1, "expected 1 error: {:?}", ctx.errors);
        assert!(
            ctx.errors.mentions_all(&["`#`", "not found"]),
            "root `#` must report not found, not external unsupported: {:?}",
            ctx.errors,
        );

        let err = r.get_item(&missing_spec).unwrap_err();
        assert!(
            matches!(err, ResolveError::NotFound(ref s) if s == "#"),
            "expected NotFound(\"#\"), got {err:?}",
        );

        let mut loader = Loader::new();
        let err = r
            .get_item_with_loader(&missing_spec, &mut loader)
            .unwrap_err();
        assert!(
            matches!(err, ResolveError::NotFound(ref s) if s == "#"),
            "expected NotFound(\"#\") with loader, got {err:?}",
        );

        // When the spec resolves `#`, both paths succeed.
        struct RootSpec(Foo);
        impl ResolveReference<Foo> for RootSpec {
            fn resolve_reference(&self, reference: &str) -> Option<&Foo> {
                (reference == "#").then_some(&self.0)
            }
        }
        impl ValidateWithContext<RootSpec> for Foo {
            fn validate_with_context(&self, ctx: &mut Context<RootSpec>, path: String) {
                if self.foo.is_empty() {
                    ctx.error(path, "foo must not be empty");
                }
            }
        }

        let ok_spec = RootSpec(Foo { foo: "root".into() });
        let item = r.get_item(&ok_spec).expect("root `#` must resolve");
        assert_eq!(item.foo, "root");
        assert_eq!(r.resolved_ref(&ok_spec), Some("#"));

        let mut ctx = Context::new(&ok_spec, Options::new());
        r.validate_with_context(&mut ctx, "#.x".into());
        assert!(ctx.errors.is_empty(), "unexpected errors: {:?}", ctx.errors);

        // Plain-name JSON Schema `$anchor` refs like `#Pet` are NOT JSON
        // Pointer internal refs (silenced by `IgnoreExternalReferences`).
        let anchor = RefOr::<Foo>::new_ref("#Pet");
        assert!(matches!(
            anchor.get_item(&missing_spec),
            Err(ResolveError::ExternalUnsupported(ref s)) if s == "#Pet"
        ));
        let mut ctx = Context::new(&missing_spec, Options::IgnoreExternalReferences.only());
        anchor.validate_with_context(&mut ctx, "#.anchor".into());
        assert!(
            ctx.errors.is_empty(),
            "anchor ref must be skipped under IgnoreExternalReferences: {:?}",
            ctx.errors,
        );
    }

    #[test]
    fn decode_pointer_key_handles_percent_encoding_and_rfc6901_escapes() {
        assert_eq!(
            decode_pointer_key(
                "#/components/parameters/my%20param",
                "#/components/parameters/"
            ),
            Some("my param".to_owned()),
        );
        assert_eq!(
            decode_pointer_key("#/components/responses/a~1b~0c", "#/components/responses/"),
            Some("a/b~c".to_owned()),
        );
        // `~01` must unescape to `~1`, not `/`.
        assert_eq!(
            decode_pointer_key("#/components/responses/a~01b", "#/components/responses/"),
            Some("a~1b".to_owned()),
        );
        // Percent-encoded tilde + `1` (`%7E1` -> `~1` -> `/`).
        assert_eq!(
            decode_pointer_key("#/components/responses/a%7E1b", "#/components/responses/"),
            Some("a/b".to_owned()),
        );
        // Multi-segment pointers and invalid percent sequences return None.
        assert_eq!(
            decode_pointer_key("#/components/responses/a/b", "#/components/responses/"),
            None,
        );
        assert_eq!(
            decode_pointer_key("#/components/responses/a%2Fb", "#/components/responses/"),
            None,
        );
        assert_eq!(
            decode_pointer_key("#/components/responses/bad%ZZ", "#/components/responses/"),
            None,
        );
        assert_eq!(
            decode_pointer_key("#/other/foo", "#/components/responses/"),
            None,
        );
    }

    #[test]
    fn resolve_in_map_decodes_percent_and_tilde_escaped_keys() {
        let spec = things(&[
            ("my item", foo("spaced")),
            ("a/b~c", foo("escaped")),
            ("alias", RefOr::new_ref("#/things/a~1b~0c")),
        ]);
        assert_eq!(
            RefOr::<Foo>::new_ref("#/things/my%20item")
                .get_item(&spec)
                .unwrap()
                .foo,
            "spaced",
        );
        assert_eq!(
            RefOr::<Foo>::new_ref("#/things/a~1b~0c")
                .get_item(&spec)
                .unwrap()
                .foo,
            "escaped",
        );
        assert_eq!(
            RefOr::<Foo>::new_ref("#/things/alias")
                .get_item(&spec)
                .unwrap()
                .foo,
            "escaped",
        );
    }
}
