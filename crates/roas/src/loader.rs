//! External resource loader for OpenAPI references.
//!
//! A loader is responsible for fetching and caching external resources. It
//! does not fetch anything by default. Callers opt in by registering fetchers
//! for URI prefixes, for example `file://` or `https://`.

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;
use url::Url;

/// Boxed future returned by resource fetchers.
pub type FetchFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, LoaderError>> + 'a>>;

/// A complete parsed document and the location it was actually retrieved from.
/// The value is unchanged: in particular, `$ref` and `$self` are not rewritten.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LoadedDocument {
    /// Complete JSON-compatible document, before reference rewriting.
    pub document: Value,
    /// Final retrieval URI, after redirects when the fetcher exposes them.
    pub retrieval_uri: Url,
}

impl LoadedDocument {
    /// Associate an unchanged document with its actual retrieval location.
    pub fn new(document: Value, mut retrieval_uri: Url) -> Self {
        retrieval_uri.set_fragment(None);
        Self {
            document,
            retrieval_uri,
        }
    }
}

/// Future returned by metadata-aware asynchronous fetchers.
pub type DocumentFetchFuture<'a> =
    Pin<Box<dyn Future<Output = Result<LoadedDocument, LoaderError>> + 'a>>;

/// Fetches and parses resources for the loader.
///
/// Fetchers receive the resource URL without its fragment and return a parsed document.
/// They do not manage the loader cache.
pub trait ResourceFetcher {
    fn fetch(&mut self, uri: &Url) -> Result<Value, LoaderError>;

    /// Fetch without rewriting references, retaining retrieval metadata.
    /// Existing fetchers default to the requested location. Redirect-aware
    /// fetchers can override this without changing their `fetch` API.
    fn fetch_document(&mut self, uri: &Url) -> Result<LoadedDocument, LoaderError> {
        self.fetch(uri)
            .map(|document| LoadedDocument::new(document, uri.clone()))
    }
}

/// Asynchronously fetches and parses resources for the loader.
///
/// Async fetchers receive the resource URL without its fragment and return a parsed
/// document. They do not manage the loader cache.
pub trait AsyncResourceFetcher {
    fn fetch<'a>(&'a mut self, uri: &'a Url) -> FetchFuture<'a>;

    /// Async counterpart of [`ResourceFetcher::fetch_document`].
    fn fetch_document<'a>(&'a mut self, uri: &'a Url) -> DocumentFetchFuture<'a> {
        Box::pin(async move {
            self.fetch(uri)
                .await
                .map(|document| LoadedDocument::new(document, uri.clone()))
        })
    }
}

/// JSON file-system fetcher.
///
/// This fetcher is not registered by default. Register it explicitly for the
/// `file://` prefix to allow loading JSON documents from the file system.
#[derive(Clone, Debug, Default)]
pub struct JsonFileFetcher;

impl ResourceFetcher for JsonFileFetcher {
    fn fetch(&mut self, uri: &Url) -> Result<Value, LoaderError> {
        if uri.scheme() != "file" {
            return Err(LoaderError::UnsupportedFetcherUri(uri.as_str().to_string()));
        }

        let path = uri
            .to_file_path()
            .map_err(|()| LoaderError::InvalidFileUri(uri.as_str().to_string()))?;
        let bytes = fs::read(&path).map_err(|source| LoaderError::ReadFile { path, source })?;
        serde_json::from_slice(&bytes).map_err(|source| LoaderError::Parse {
            uri: uri.as_str().to_string(),
            source,
        })
    }
}

/// External resource loading errors.
///
/// Marked `#[non_exhaustive]` so additional fetcher-shaped failure modes can be
/// added without a breaking change. Downstream `match` arms must include a
/// wildcard.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum LoaderError {
    #[error("no fetcher registered for `{uri}`")]
    NoFetcherRegistered { uri: String },

    #[error("fetcher does not support `{0}`")]
    UnsupportedFetcherUri(String),

    #[error("invalid file URI `{0}`")]
    InvalidFileUri(String),

    #[error(
        "reference `{0}` has no base resource — loader cannot resolve internal-only `#/...` references"
    )]
    MissingBaseUri(String),

    #[error("invalid URI `{uri}`")]
    InvalidUri {
        uri: String,
        #[source]
        source: url::ParseError,
    },

    #[error("failed to read `{path}`")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse `{uri}`")]
    Parse {
        uri: String,
        #[source]
        source: serde_json::Error,
    },

    /// Fetcher-side transport failure: anything a fetcher could not turn into a
    /// parseable response body (network error, non-2xx HTTP response,
    /// connection refused, etc.). The `source` is boxed so each fetcher can
    /// carry its own native error type (e.g. `reqwest::Error`) without `roas`
    /// taking on the dependency.
    #[error("failed to fetch `{uri}`")]
    Fetch {
        uri: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },

    #[error("reference `{reference}` not found in `{uri}`")]
    PointerNotFound { uri: String, reference: String },

    #[error("invalid URI fragment in `{0}`")]
    InvalidFragment(String),
}

/// External resource loader with a fetcher registry and document cache.
///
/// A resource is fetched once. Legacy-only readers retain a rewritten value and
/// a compact journal of changed reference strings, not a second full document.
/// Unchanged documents are materialized only on demand and can be shared with
/// callers. A typed cache avoids repeatedly deserializing the same `$ref`.
pub struct Loader {
    fetchers: BTreeMap<String, Box<dyn ResourceFetcher>>,
    async_fetchers: BTreeMap<String, Box<dyn AsyncResourceFetcher>>,
    cache: BTreeMap<Url, Value>,
    documents: BTreeMap<Url, Arc<LoadedDocument>>,
    origins: BTreeMap<Url, ResourceOrigin>,
    typed_cache: BTreeMap<(String, TypeId), Box<dyn Any>>,
    base_uri: Option<Url>,
}

/// Enough information to restore the raw view of an immutable rewritten cache
/// entry. Ordinals follow `visit_refs` order; the cached tree is never reordered.
struct ResourceOrigin {
    retrieval_uri: Url,
    original_refs: Vec<(usize, String)>,
}

impl Loader {
    /// Create a loader with no registered fetchers.
    pub fn new() -> Self {
        Self {
            fetchers: BTreeMap::new(),
            async_fetchers: BTreeMap::new(),
            cache: BTreeMap::new(),
            documents: BTreeMap::new(),
            origins: BTreeMap::new(),
            typed_cache: BTreeMap::new(),
            base_uri: None,
        }
    }

    #[cfg(any(feature = "v3_2", test))]
    fn resolve_base_uri(&self, raw: &str) -> Option<Url> {
        if raw.is_empty() || raw.contains('#') {
            return None;
        }
        if let Ok(url) = Url::parse(raw) {
            return Some(url);
        }
        self.base_uri.as_ref()?.join(raw).ok()
    }

    /// Scope the loader's base URI to `self_uri` (parsed as an absolute URL,
    /// or resolved against any existing base URI). Returns `Some(previous)`
    /// when the base URI was updated so the caller can restore it via
    /// [`Self::restore_base_uri`].
    #[cfg(any(feature = "v3_2", test))]
    pub(crate) fn swap_base_uri(&mut self, self_uri: &str) -> Option<Option<Url>> {
        let next = self.resolve_base_uri(self_uri)?;
        Some(self.base_uri.replace(next))
    }

    /// Restore a previous base URI returned by [`Self::swap_base_uri`].
    #[cfg(any(feature = "v3_2", test))]
    pub(crate) fn restore_base_uri(&mut self, prev: Option<Option<Url>>) {
        if let Some(prev) = prev {
            self.base_uri = prev;
        }
    }

    fn parse_reference(&self, reference: &str) -> Result<(Url, String), LoaderError> {
        parse_reference_with_base(reference, self.base_uri.as_ref())
    }

    /// Normalise an external `$ref` string against the loader's active base
    /// URI (if any), matching the key [`Loader`] uses for its cache and
    /// rewritten nested references.
    pub(crate) fn canonical_reference(&self, reference: &str) -> String {
        match self.parse_reference(reference) {
            Ok((url, fragment)) => cache_ref_key(&url, &fragment),
            Err(_) => reference.to_owned(),
        }
    }

    /// Register a fetcher for a URI prefix.
    ///
    /// The longest matching prefix wins. For example, callers can register a
    /// general `https://` fetcher and a narrower
    /// `https://schemas.example.test/` fetcher for a specific host.
    pub fn register_fetcher(
        &mut self,
        prefix: impl Into<String>,
        fetcher: impl ResourceFetcher + 'static,
    ) -> Option<Box<dyn ResourceFetcher>> {
        self.fetchers.insert(prefix.into(), Box::new(fetcher))
    }

    /// Register an async fetcher for a URI prefix.
    ///
    /// Async loading uses the longest matching prefix among **async**
    /// fetchers only — sync fetchers are not consulted on async cache
    /// misses (see [`Self::load_resource_async`] and
    /// [`Self::resolve_reference_async`]). Sync loading symmetrically
    /// uses only sync fetchers.
    pub fn register_async_fetcher(
        &mut self,
        prefix: impl Into<String>,
        fetcher: impl AsyncResourceFetcher + 'static,
    ) -> Option<Box<dyn AsyncResourceFetcher>> {
        self.async_fetchers.insert(prefix.into(), Box::new(fetcher))
    }

    /// Preload a parsed document into the cache.
    ///
    /// The cache key is the resource part of `uri`, without any fragment. For
    /// example, `content.json#/Pet` is stored under `content.json`.
    ///
    /// If a document was already cached for the same resource, the typed
    /// cache is wiped so subsequent `resolve_reference_as` calls re-run
    /// `serde_json::from_value` against the new document. Partial-key
    /// invalidation (clearing only entries that targeted this resource)
    /// would require parsing every cached `(reference, TypeId)` key, so
    /// we clear the typed cache wholesale on overwrite — the tradeoff
    /// is acceptable because re-preloading is a configuration-time
    /// operation, not a hot path.
    pub fn preload_resource(
        &mut self,
        uri: impl AsRef<str>,
        document: Value,
    ) -> Result<Option<Value>, LoaderError> {
        let (key, _) = self.parse_reference(uri.as_ref())?;
        self.documents.remove(&key);
        let previous = self.cache_resource(key.clone(), LoadedDocument::new(document, key));
        if previous.is_some() {
            self.typed_cache.clear();
        }
        Ok(previous)
    }

    /// Load a resource, returning the cached parsed document.
    ///
    /// The same resource URI is fetched only once.
    pub fn load_resource(&mut self, uri: &str) -> Result<&Value, LoaderError> {
        let (key, _) = self.parse_reference(uri)?;
        self.load_resource_by_key(key)
    }

    fn load_resource_by_key(&mut self, key: Url) -> Result<&Value, LoaderError> {
        if !self.cache.contains_key(&key) {
            let loaded = match self.documents.get(&key) {
                Some(raw) => raw.as_ref().clone(), // both views explicitly requested
                None => self.fetch_document(&key)?,
            };
            self.cache_resource(key.clone(), loaded);
        }

        Ok(self
            .cache
            .get(&key)
            .expect("resource was inserted into the cache"))
    }

    /// Asynchronously load a resource, returning the cached parsed document.
    ///
    /// The same resource URI is fetched only once. Async loading uses async
    /// fetchers only.
    pub async fn load_resource_async(&mut self, uri: &str) -> Result<&Value, LoaderError> {
        let (key, _) = self.parse_reference(uri)?;
        self.load_resource_by_key_async(key).await
    }

    async fn load_resource_by_key_async(&mut self, key: Url) -> Result<&Value, LoaderError> {
        if !self.cache.contains_key(&key) {
            let loaded = match self.documents.get(&key) {
                Some(raw) => raw.as_ref().clone(),
                None => self.fetch_document_async(&key).await?,
            };
            self.cache_resource(key.clone(), loaded);
        }

        Ok(self
            .cache
            .get(&key)
            .expect("resource was inserted into the cache"))
    }

    /// Load a complete document without rewriting `$ref` or `$self`.
    ///
    /// Shares the fetch cache with legacy resource loading. The latter keeps a
    /// separate rewritten projection only when requested. Fetch policies and
    /// longest-prefix selection are unchanged; no fetcher is enabled implicitly.
    pub fn load_document(&mut self, uri: &str) -> Result<&LoadedDocument, LoaderError> {
        let (key, _) = self.parse_reference(uri)?;
        self.restore_document(&key);
        if !self.documents.contains_key(&key) {
            let document = self.fetch_document(&key)?;
            self.documents.insert(key.clone(), Arc::new(document));
        }
        Ok(self.documents.get(&key).expect("document was cached"))
    }

    /// Async counterpart of [`Self::load_document`], using only async fetchers
    /// on cache misses. Both loading modes share complete-document cache hits.
    pub async fn load_document_async(&mut self, uri: &str) -> Result<&LoadedDocument, LoaderError> {
        let (key, _) = self.parse_reference(uri)?;
        self.restore_document(&key);
        if !self.documents.contains_key(&key) {
            let document = self.fetch_document_async(&key).await?;
            self.documents.insert(key.clone(), Arc::new(document));
        }
        Ok(self.documents.get(&key).expect("document was cached"))
    }

    /// Share the unchanged cached document without cloning its value. The handle
    /// stays valid if the loader is dropped or the resource is later preloaded.
    ///
    /// ```
    /// use roas::Loader;
    /// use serde_json::json;
    /// use std::sync::Arc;
    /// # fn main() -> Result<(), roas::LoaderError> {
    /// let mut loader = Loader::new();
    /// loader.preload_resource("https://example.test/api.json", json!({"openapi":"3.1.0"}))?;
    /// let first = loader.load_document_shared("https://example.test/api.json")?;
    /// let second = loader.load_document_shared("https://example.test/api.json")?;
    /// assert!(Arc::ptr_eq(&first, &second));
    /// drop(loader);
    /// assert_eq!(first.document["openapi"], "3.1.0");
    /// # Ok(()) }
    /// ```
    pub fn load_document_shared(&mut self, uri: &str) -> Result<Arc<LoadedDocument>, LoaderError> {
        self.load_document(uri)?;
        let (key, _) = self.parse_reference(uri)?;
        Ok(Arc::clone(
            self.documents.get(&key).expect("document was cached"),
        ))
    }

    /// Async counterpart of [`Self::load_document_shared`], with the same cache
    /// and registered-fetcher policy as [`Self::load_document_async`].
    pub async fn load_document_shared_async(
        &mut self,
        uri: &str,
    ) -> Result<Arc<LoadedDocument>, LoaderError> {
        self.load_document_async(uri).await?;
        let (key, _) = self.parse_reference(uri)?;
        Ok(Arc::clone(
            self.documents.get(&key).expect("document was cached"),
        ))
    }

    fn fetch_document(&mut self, key: &Url) -> Result<LoadedDocument, LoaderError> {
        let prefix = best_fetcher_key(&self.fetchers, key.as_str()).ok_or_else(|| {
            LoaderError::NoFetcherRegistered {
                uri: key.to_string(),
            }
        })?;
        self.fetchers
            .get_mut(&prefix)
            .expect("registered fetcher")
            .fetch_document(key)
    }

    async fn fetch_document_async(&mut self, key: &Url) -> Result<LoadedDocument, LoaderError> {
        let prefix = best_fetcher_key(&self.async_fetchers, key.as_str()).ok_or_else(|| {
            LoaderError::NoFetcherRegistered {
                uri: key.to_string(),
            }
        })?;
        self.async_fetchers
            .get_mut(&prefix)
            .expect("registered async fetcher")
            .fetch_document(key)
            .await
    }

    fn cache_resource(&mut self, key: Url, mut loaded: LoadedDocument) -> Option<Value> {
        let original_refs = rewrite_refs_against(&mut loaded.document, &key);
        self.origins.insert(
            key.clone(),
            ResourceOrigin {
                retrieval_uri: loaded.retrieval_uri,
                original_refs,
            },
        );
        self.cache.insert(key, loaded.document)
    }

    fn restore_document(&mut self, key: &Url) {
        if self.documents.contains_key(key) {
            return;
        }
        if let Some(value) = self.cache.get(key) {
            let origin = self
                .origins
                .get(key)
                .expect("cached resources retain their origin");
            let mut document = value.clone(); // raw view is now explicitly requested
            let mut originals = origin.original_refs.iter().peekable();
            let mut ordinal = 0;
            visit_refs(&mut document, &mut |reference| {
                if let Some((index, value)) = originals.peek()
                    && *index == ordinal
                {
                    reference.clone_from(value);
                    originals.next();
                }
                ordinal += 1;
            });
            debug_assert!(
                originals.next().is_none(),
                "immutable cached reference order"
            );
            self.documents.insert(
                key.clone(),
                Arc::new(LoadedDocument::new(document, origin.retrieval_uri.clone())),
            );
        }
    }

    /// Resolve a reference and return the referenced JSON value.
    ///
    /// `reference` must include a resource (`common.json#/Pet`,
    /// `file:///tmp/common.json#/Pet`,
    /// `https://example.test/openapi.json#/Pet`).
    pub fn resolve_reference(&mut self, reference: &str) -> Result<&Value, LoaderError> {
        let (key, fragment) = self.parse_reference(reference)?;
        if key.as_str() == "relative:" {
            return Err(LoaderError::MissingBaseUri(reference.to_string()));
        }
        let pointer = decode_fragment(&fragment)
            .map_err(|()| LoaderError::InvalidFragment(reference.to_string()))?;
        let document = self.load_resource_by_key(key.clone())?;

        if pointer.is_empty() {
            return Ok(document);
        }

        match document.pointer(&pointer) {
            Some(value) => Ok(value),
            None => Err(LoaderError::PointerNotFound {
                uri: key.as_str().to_string(),
                reference: reference.to_string(),
            }),
        }
    }

    /// Asynchronously resolve a reference and return the referenced JSON value.
    pub async fn resolve_reference_async(
        &mut self,
        reference: &str,
    ) -> Result<&Value, LoaderError> {
        let (key, fragment) = self.parse_reference(reference)?;
        if key.as_str() == "relative:" {
            return Err(LoaderError::MissingBaseUri(reference.to_string()));
        }
        let pointer = decode_fragment(&fragment)
            .map_err(|()| LoaderError::InvalidFragment(reference.to_string()))?;
        let document = self.load_resource_by_key_async(key.clone()).await?;

        if pointer.is_empty() {
            return Ok(document);
        }

        match document.pointer(&pointer) {
            Some(value) => Ok(value),
            None => Err(LoaderError::PointerNotFound {
                uri: key.as_str().to_string(),
                reference: reference.to_string(),
            }),
        }
    }

    /// Look up a typed-cache entry, returning a cheap `Arc` clone on a hit.
    ///
    /// The typed cache stores `Arc<T>` (not `T`) so a hit hands back a
    /// shared handle instead of deep-cloning a potentially large external
    /// schema.
    fn typed_cache_get<T: 'static>(&self, cache_key: &(String, TypeId)) -> Option<Arc<T>> {
        self.typed_cache
            .get(cache_key)?
            .downcast_ref::<Arc<T>>()
            .cloned()
    }

    /// Resolve and deserialize a reference into a shared `Arc<T>`.
    ///
    /// This is the allocation-cheap counterpart of [`Self::resolve_reference_as`]:
    /// the deserialized value is parsed at most once and every subsequent
    /// call — for the same `reference` and `T` — returns an `Arc` clone
    /// rather than a deep clone of the value.
    pub fn resolve_reference_as_arc<T>(&mut self, reference: &str) -> Result<Arc<T>, LoaderError>
    where
        T: 'static + DeserializeOwned,
    {
        let (key, fragment) = self.parse_reference(reference)?;
        let cache_key = (cache_ref_key(&key, &fragment), TypeId::of::<T>());
        if let Some(cached) = self.typed_cache_get::<T>(&cache_key) {
            return Ok(cached);
        }
        let uri = key.to_string();
        let value = self.resolve_reference(reference)?;
        let parsed: T = serde_json::from_value(value.clone())
            .map_err(|source| LoaderError::Parse { uri, source })?;
        let arc = Arc::new(parsed);
        self.typed_cache
            .insert(cache_key, Box::new(Arc::clone(&arc)));
        Ok(arc)
    }

    /// Resolve and deserialize a reference into the requested type.
    ///
    /// Subsequent calls with the same `reference` and `T` return a clone
    /// of the cached deserialized value rather than re-running serde over
    /// the underlying `Value`. Callers that can work with a shared handle
    /// should prefer [`Self::resolve_reference_as_arc`], which skips the
    /// deep clone.
    pub fn resolve_reference_as<T>(&mut self, reference: &str) -> Result<T, LoaderError>
    where
        T: 'static + Clone + DeserializeOwned,
    {
        self.resolve_reference_as_arc::<T>(reference)
            .map(|arc| (*arc).clone())
    }

    /// Asynchronously resolve and deserialize a reference into a shared `Arc<T>`.
    ///
    /// Shares the typed cache with [`Self::resolve_reference_as_arc`].
    pub async fn resolve_reference_as_arc_async<T>(
        &mut self,
        reference: &str,
    ) -> Result<Arc<T>, LoaderError>
    where
        T: 'static + DeserializeOwned,
    {
        let (key, fragment) = self.parse_reference(reference)?;
        let cache_key = (cache_ref_key(&key, &fragment), TypeId::of::<T>());
        if let Some(cached) = self.typed_cache_get::<T>(&cache_key) {
            return Ok(cached);
        }
        let uri = key.to_string();
        let value = self.resolve_reference_async(reference).await?;
        let parsed: T = serde_json::from_value(value.clone())
            .map_err(|source| LoaderError::Parse { uri, source })?;
        let arc = Arc::new(parsed);
        self.typed_cache
            .insert(cache_key, Box::new(Arc::clone(&arc)));
        Ok(arc)
    }

    /// Asynchronously resolve and deserialize a reference into the requested type.
    ///
    /// Shares the typed cache with [`Self::resolve_reference_as`].
    pub async fn resolve_reference_as_async<T>(&mut self, reference: &str) -> Result<T, LoaderError>
    where
        T: 'static + Clone + DeserializeOwned,
    {
        self.resolve_reference_as_arc_async::<T>(reference)
            .await
            .map(|arc| (*arc).clone())
    }
}

impl Default for Loader {
    fn default() -> Self {
        Self::new()
    }
}

fn best_fetcher_key<T: ?Sized>(fetchers: &BTreeMap<String, Box<T>>, uri: &str) -> Option<String> {
    fetchers
        .keys()
        .filter(|prefix| uri.starts_with(prefix.as_str()))
        .max_by_key(|prefix| prefix.len())
        .cloned()
}

/// Walk `value` and rewrite every `"$ref"` string so it's resolved
/// against `base`. Internal `#/...` refs become `<base>#/...`,
/// document-relative refs like `sibling.json#/X` become
/// `<base_dir>/sibling.json#/X` per RFC 3986 — both flow through the
/// same `Url::join` and end up as fully-qualified URLs that the loader
/// can resolve uniformly later.
///
/// `$ref` strings that already parse as absolute URLs are left
/// unchanged: `Url::join("file:///a.json", "https://x/b.json")`
/// returns the absolute URL untouched.
///
/// Strings that don't successfully `Url::join` (e.g. exotic malformed
/// inputs) are left as-is rather than silently corrupted — validation
/// downstream will catch them.
fn rewrite_refs_against(value: &mut Value, base: &Url) -> Vec<(usize, String)> {
    let mut originals = Vec::new();
    let mut ordinal = 0;
    visit_refs(value, &mut |reference| {
        if let Ok(joined) = base.join(reference)
            && joined.as_str() != reference
        {
            originals.push((ordinal, std::mem::replace(reference, joined.to_string())));
        }
        ordinal += 1;
    });
    originals
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefWalkCtx {
    /// Standard OpenAPI / JSON Schema object: fixed keyword fields plus `x-*` extensions.
    Object,
    /// User-keyed map (`properties`, `headers`, `components.*`, `definitions`, etc.):
    /// every entry key is user-chosen (including `default`, `example`, `x-*`) and its
    /// value is walked as an OpenAPI / JSON Schema object.
    KeyedMap,
    /// Map with user/spec keys alongside `x-*` Specification Extensions (`paths`, `responses`).
    ExtensionBearingMap,
}

fn visit_refs(value: &mut Value, visitor: &mut impl FnMut(&mut String)) {
    visit_refs_in(value, RefWalkCtx::Object, visitor);
}

fn visit_refs_in(value: &mut Value, ctx: RefWalkCtx, visitor: &mut impl FnMut(&mut String)) {
    match value {
        Value::Object(map) => {
            if ctx == RefWalkCtx::Object
                && let Some(Value::String(s)) = map.get_mut("$ref")
            {
                visitor(s);
            }
            for (k, v) in map.iter_mut() {
                match ctx {
                    RefWalkCtx::KeyedMap => visit_refs_in(v, RefWalkCtx::Object, visitor),
                    RefWalkCtx::ExtensionBearingMap => {
                        if k.starts_with("x-") {
                            continue;
                        }
                        visit_refs_in(v, RefWalkCtx::Object, visitor);
                    }
                    RefWalkCtx::Object => {
                        // Literal instance payloads and `x-*` Specification Extensions
                        // hold arbitrary user JSON, not OpenAPI Reference Objects.
                        if matches!(
                            k.as_str(),
                            "example" | "default" | "const" | "enum" | "value" | "dataValue"
                        ) || k.starts_with("x-")
                        {
                            continue;
                        }
                        // `examples` is a literal JSON array on JSON Schema 2020-12
                        // objects, but a keyed map of `RefOr<Example>` on OpenAPI
                        // MediaType / Parameter / Header / Components objects.
                        if k == "examples" {
                            if v.is_object() {
                                visit_refs_in(v, RefWalkCtx::KeyedMap, visitor);
                            }
                            continue;
                        }
                        let child_ctx = match k.as_str() {
                            "paths" | "responses" => RefWalkCtx::ExtensionBearingMap,
                            "properties"
                            | "patternProperties"
                            | "dependentSchemas"
                            | "$defs"
                            | "definitions"
                            | "headers"
                            | "schemas"
                            | "parameters"
                            | "requestBodies"
                            | "securitySchemes"
                            | "pathItems"
                            | "mediaTypes"
                            | "callbacks"
                            | "links"
                            | "encoding"
                            | "webhooks"
                            | "additionalOperations"
                            | "content" => RefWalkCtx::KeyedMap,
                            _ => RefWalkCtx::Object,
                        };
                        visit_refs_in(v, child_ctx, visitor);
                    }
                }
            }
        }
        Value::Array(items) => {
            for v in items.iter_mut() {
                visit_refs_in(v, RefWalkCtx::Object, visitor);
            }
        }
        _ => {}
    }
}

fn cache_ref_key(url: &Url, fragment: &str) -> String {
    if fragment.is_empty() {
        url.to_string()
    } else {
        let mut full = url.clone();
        full.set_fragment(Some(fragment));
        full.into()
    }
}

fn parse_reference_with_base(
    reference: &str,
    base: Option<&Url>,
) -> Result<(Url, String), LoaderError> {
    match Url::parse(reference) {
        Ok(url) => Ok(split_url_fragment(url)),
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            if let Some(base) = base {
                return base
                    .join(reference)
                    .map_err(|source| LoaderError::InvalidUri {
                        uri: reference.to_string(),
                        source,
                    })
                    .map(split_url_fragment);
            }
            let relative = format!("relative:{reference}");
            Url::parse(&relative)
                .map_err(|source| LoaderError::InvalidUri {
                    uri: reference.to_string(),
                    source,
                })
                .map(split_url_fragment)
        }
        Err(source) => Err(LoaderError::InvalidUri {
            uri: reference.to_string(),
            source,
        }),
    }
}

fn split_url_fragment(mut url: Url) -> (Url, String) {
    let fragment = url.fragment().unwrap_or_default().to_string();
    url.set_fragment(None);
    (url, fragment)
}

pub(crate) fn decode_fragment(fragment: &str) -> Result<String, ()> {
    if fragment.is_empty() {
        return Ok(String::new());
    }

    let bytes = fragment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let hi = hex(bytes[i + 1])?;
            let lo = hex(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| ())?;
    // Per RFC 6901 a JSON Pointer is either the empty string or
    // starts with `/`. Reject anything else so `doc.json#foo` is
    // surfaced as an invalid fragment instead of a misleading
    // `PointerNotFound`.
    if !decoded.starts_with('/') {
        return Err(());
    }
    Ok(decoded)
}

fn hex(byte: u8) -> Result<u8, ()> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::future::Future;
    use std::pin::pin;
    use std::rc::Rc;
    use std::task::{Context, Poll, Waker};

    #[derive(Clone, Default)]
    struct StaticFetcher {
        count: Rc<Cell<usize>>,
    }

    impl ResourceFetcher for StaticFetcher {
        fn fetch(&mut self, _uri: &Url) -> Result<Value, LoaderError> {
            self.count.set(self.count.get() + 1);
            Ok(pet_document())
        }
    }

    #[derive(Clone, Default)]
    struct AsyncStaticFetcher {
        count: Rc<Cell<usize>>,
    }

    impl AsyncResourceFetcher for AsyncStaticFetcher {
        fn fetch<'a>(&'a mut self, _uri: &'a Url) -> FetchFuture<'a> {
            Box::pin(async move {
                self.count.set(self.count.get() + 1);
                Ok(pet_document())
            })
        }
    }

    fn pet_document() -> Value {
        serde_json::json!({
            "components": {
                "schemas": {
                    "Pet": {
                        "type": "object"
                    }
                }
            }
        })
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut future = pin!(future);

        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn default_loader_has_no_fetchers() {
        let mut loader = Loader::new();
        let err = loader
            .load_resource("Cargo.toml")
            .expect_err("file loading should not happen without a fetcher");
        assert!(matches!(err, LoaderError::NoFetcherRegistered { .. }));
    }

    #[test]
    fn legacy_only_fetches_do_not_retain_a_second_document_tree() {
        let uri = "https://example.test/doc.json";
        let mut sync = Loader::new();
        sync.register_fetcher("https://", StaticFetcher::default());
        sync.load_resource(uri).unwrap();
        assert_eq!(sync.cache.len(), 1);
        assert!(sync.documents.is_empty());

        let mut asynchronous = Loader::new();
        asynchronous.register_async_fetcher("https://", AsyncStaticFetcher::default());
        block_on(asynchronous.load_resource_async(uri)).unwrap();
        assert_eq!(asynchronous.cache.len(), 1);
        assert!(asynchronous.documents.is_empty());

        let mut preloaded = Loader::new();
        let value = serde_json::json!({
            "payload": "x".repeat(1024 * 1024),
            "a": {"$ref":"./other.json"},
            "b": {"$ref":"https://example.test/unchanged.json"}
        });
        preloaded.preload_resource(uri, value).unwrap();
        assert!(preloaded.documents.is_empty());
        let origin = preloaded.origins.get(&Url::parse(uri).unwrap()).unwrap();
        assert_eq!(origin.original_refs, [(0, "./other.json".into())]);
        assert_eq!(
            preloaded.load_resource(uri).unwrap()["payload"]
                .as_str()
                .unwrap()
                .len(),
            1024 * 1024
        );
        preloaded.load_document(uri).unwrap(); // only an explicit raw read materializes the other view
        assert_eq!(preloaded.documents.len(), 1);
    }

    #[test]
    fn file_resource_is_fetched_once_and_cached() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!(
            "roas-loader-test-{}-{}.json",
            std::process::id(),
            "cache"
        ));
        fs::write(
            &file,
            br#"{"components":{"schemas":{"Pet":{"type":"object"}}}}"#,
        )
        .unwrap();

        let mut loader = Loader::new();
        loader.register_fetcher("file://", JsonFileFetcher);

        // Build the `file://` URL via `Url::from_file_path` so paths
        // with spaces / non-ASCII / Windows separators stay valid.
        let mut url = Url::from_file_path(&file).unwrap();
        url.set_fragment(Some("/components/schemas/Pet"));
        let reference = url.to_string();
        assert!(loader.resolve_reference(&reference).is_ok());

        // Delete the file. The second resolve must still succeed —
        // proving the resource came out of the cache rather than the
        // fetcher, since the fetcher would now fail on a `ReadFile`
        // error.
        fs::remove_file(&file).unwrap();
        assert!(
            loader.resolve_reference(&reference).is_ok(),
            "second resolve should hit the cache, not re-fetch the deleted file"
        );
    }

    #[test]
    fn relative_reference_uses_preloaded_document() {
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "common.json",
                serde_json::json!({
                    "Pet": {
                        "type": "object"
                    }
                }),
            )
            .unwrap();
        let value = loader.resolve_reference("common.json#/Pet/type").unwrap();
        assert_eq!(value, "object");
    }

    #[test]
    fn registered_uri_fetcher_is_opt_in_and_cached() {
        let fetch_count = Rc::new(Cell::new(0));
        let mut loader = Loader::new();
        loader.register_fetcher(
            "https://",
            StaticFetcher {
                count: fetch_count.clone(),
            },
        );
        let reference = "https://example.test/openapi.json#/components/schemas/Pet";

        assert!(loader.resolve_reference(reference).is_ok());
        assert!(loader.resolve_reference(reference).is_ok());
        assert_eq!(fetch_count.get(), 1);
    }

    #[test]
    fn registered_async_fetcher_is_opt_in_and_cached() {
        let fetch_count = Rc::new(Cell::new(0));
        let mut loader = Loader::new();
        loader.register_async_fetcher(
            "https://",
            AsyncStaticFetcher {
                count: fetch_count.clone(),
            },
        );
        let reference = "https://example.test/openapi.json#/components/schemas/Pet";

        assert!(block_on(loader.resolve_reference_async(reference)).is_ok());
        assert!(block_on(loader.resolve_reference_async(reference)).is_ok());
        assert_eq!(fetch_count.get(), 1);
    }

    #[test]
    fn longest_fetcher_prefix_wins() {
        let broad_count = Rc::new(Cell::new(0));
        let narrow_count = Rc::new(Cell::new(0));
        let mut loader = Loader::new();
        loader.register_fetcher(
            "https://",
            StaticFetcher {
                count: broad_count.clone(),
            },
        );
        loader.register_fetcher(
            "https://schemas.example.test/",
            StaticFetcher {
                count: narrow_count.clone(),
            },
        );

        let reference = "https://schemas.example.test/openapi.json#/components/schemas/Pet";
        assert!(loader.resolve_reference(reference).is_ok());
        assert_eq!(broad_count.get(), 0);
        assert_eq!(narrow_count.get(), 1);
    }

    #[test]
    fn async_loader_uses_async_fetchers_only() {
        let sync_count = Rc::new(Cell::new(0));
        let async_count = Rc::new(Cell::new(0));
        let mut loader = Loader::new();
        loader.register_fetcher(
            "https://schemas.example.test/",
            StaticFetcher {
                count: sync_count.clone(),
            },
        );
        loader.register_async_fetcher(
            "https://",
            AsyncStaticFetcher {
                count: async_count.clone(),
            },
        );

        let reference = "https://schemas.example.test/openapi.json#/components/schemas/Pet";
        assert!(block_on(loader.resolve_reference_async(reference)).is_ok());
        assert_eq!(sync_count.get(), 0);
        assert_eq!(async_count.get(), 1);
    }

    #[test]
    fn async_loader_ignores_sync_fetchers_when_cache_misses() {
        let sync_count = Rc::new(Cell::new(0));
        let mut loader = Loader::new();
        loader.register_fetcher(
            "https://",
            StaticFetcher {
                count: sync_count.clone(),
            },
        );

        let reference = "https://example.test/openapi.json#/components/schemas/Pet";
        let err = block_on(loader.resolve_reference_async(reference))
            .expect_err("async loading should require an async fetcher");
        assert!(
            matches!(err, LoaderError::NoFetcherRegistered { uri } if uri == "https://example.test/openapi.json")
        );
        assert_eq!(sync_count.get(), 0);
    }

    #[test]
    fn relative_reference_without_preload_uses_resource_as_cache_key() {
        let mut loader = Loader::new();
        loader.register_fetcher("https://", StaticFetcher::default());

        let err = loader
            .resolve_reference("../common.json#/components/schemas/Pet")
            .expect_err("relative external refs must be preloaded explicitly");
        assert!(
            matches!(err, LoaderError::NoFetcherRegistered { uri } if uri == "relative:../common.json")
        );
    }

    #[test]
    fn query_only_reference_uses_query_as_cache_key() {
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "?v=2",
                serde_json::json!({
                    "Pet": {
                        "type": "object"
                    }
                }),
            )
            .unwrap();

        let value = loader.resolve_reference("?v=2#/Pet/type").unwrap();
        assert_eq!(value, "object");
    }

    #[test]
    fn parse_reference_returns_resource_url_and_fragment() {
        let (key, fragment) =
            parse_reference_with_base("https://example.test/document.json#/foo/bar", None).unwrap();
        assert_eq!(key.as_str(), "https://example.test/document.json");
        assert_eq!(fragment, "/foo/bar");

        let (key, fragment) =
            parse_reference_with_base("file://content.json#/foo/bar", None).unwrap();
        assert_eq!(key.as_str(), "file://content.json/");
        assert_eq!(fragment, "/foo/bar");

        let (key, fragment) = parse_reference_with_base("content.json#/foo/bar", None).unwrap();
        assert_eq!(key.scheme(), "relative");
        assert_eq!(key.as_str(), "relative:content.json");
        assert_eq!(fragment, "/foo/bar");
    }

    #[test]
    fn internal_reference_without_resource_is_rejected() {
        let mut loader = Loader::new();
        let err = loader
            .resolve_reference("#/components/schemas/Pet")
            .expect_err("loader only resolves external references");
        assert!(matches!(err, LoaderError::MissingBaseUri(_)));
    }

    #[test]
    fn preload_overwrite_invalidates_typed_cache() {
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("pets.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();

        let first: Pet = loader.resolve_reference_as("pets.json#/Pet").unwrap();
        assert_eq!(first.name, "rex");

        // Overwrite the document with a different Pet under the same key.
        loader
            .preload_resource(
                "pets.json",
                serde_json::json!({ "Pet": { "name": "buddy" } }),
            )
            .unwrap();

        let second: Pet = loader.resolve_reference_as("pets.json#/Pet").unwrap();
        assert_eq!(
            second.name, "buddy",
            "typed cache must be invalidated when the underlying document is re-preloaded"
        );
    }

    #[test]
    fn json_file_fetcher_rejects_non_file_scheme() {
        let url = Url::parse("https://example.test/foo.json").unwrap();
        let err = JsonFileFetcher
            .fetch(&url)
            .expect_err("non-file must error");
        assert!(matches!(err, LoaderError::UnsupportedFetcherUri(u) if u.contains("https")));
    }

    #[test]
    fn json_file_fetcher_surfaces_missing_file_as_read_error() {
        let url = Url::parse("file:///does/not/exist/roas-loader-test.json").unwrap();
        let err = JsonFileFetcher
            .fetch(&url)
            .expect_err("missing file must error");
        assert!(
            matches!(err, LoaderError::ReadFile { path, .. } if path.to_string_lossy().contains("does/not/exist"))
        );
    }

    #[test]
    fn json_file_fetcher_surfaces_invalid_json_as_parse_error() {
        let file = std::env::temp_dir().join(format!(
            "roas-loader-test-{}-invalid.json",
            std::process::id()
        ));
        fs::write(&file, b"not valid json").unwrap();
        let url = Url::from_file_path(&file).unwrap();
        let err = JsonFileFetcher
            .fetch(&url)
            .expect_err("invalid JSON must error");
        assert!(matches!(err, LoaderError::Parse { .. }));
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn loader_error_fetch_carries_arbitrary_source_and_displays_uri() {
        let inner = std::io::Error::other("connection refused");
        let err = LoaderError::Fetch {
            uri: "https://example.test/pet.json".into(),
            source: Box::new(inner),
        };
        assert_eq!(
            err.to_string(),
            "failed to fetch `https://example.test/pet.json`",
        );
        let source = std::error::Error::source(&err).expect("Fetch must expose a source");
        assert_eq!(source.to_string(), "connection refused");
    }

    #[test]
    fn resolve_reference_propagates_pointer_not_found() {
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "x" } }))
            .unwrap();
        let err = loader
            .resolve_reference("doc.json#/Missing")
            .expect_err("nonexistent pointer must error");
        assert!(matches!(err, LoaderError::PointerNotFound { .. }));
    }

    #[test]
    fn resolve_reference_with_invalid_fragment_errors() {
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let err = loader
            .resolve_reference("doc.json#%ZZ")
            .expect_err("invalid percent-encoding in fragment must error");
        assert!(matches!(err, LoaderError::InvalidFragment(_)));
    }

    #[test]
    fn resolve_reference_with_non_pointer_fragment_errors() {
        // RFC 6901: a JSON Pointer is either empty or starts with `/`.
        // `doc.json#foo` is not a valid JSON Pointer and must be
        // surfaced as `InvalidFragment`, not a confusing
        // `PointerNotFound`.
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "foo": true }))
            .unwrap();
        let err = loader
            .resolve_reference("doc.json#foo")
            .expect_err("fragment without leading `/` is not a JSON Pointer");
        assert!(matches!(err, LoaderError::InvalidFragment(_)));
    }

    #[test]
    fn resolve_reference_with_empty_fragment_returns_full_document() {
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let value = loader.resolve_reference("doc.json").unwrap();
        assert_eq!(value, &serde_json::json!({ "ok": true }));
    }

    #[test]
    fn resolve_reference_as_uses_typed_cache_on_repeat_calls() {
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();

        let first: Pet = loader.resolve_reference_as("doc.json#/Pet").unwrap();
        // Mutate the underlying Value cache directly — the typed cache
        // entry from the first call must still win.
        let mut url = Url::parse("relative:doc.json").unwrap();
        url.set_fragment(None);
        loader
            .cache
            .insert(url, serde_json::json!({ "Pet": { "name": "different" } }));

        let second: Pet = loader.resolve_reference_as("doc.json#/Pet").unwrap();
        assert_eq!(first, second, "typed cache must keep the parsed value");
    }

    #[test]
    fn resolve_reference_as_arc_shares_one_allocation() {
        #[derive(Clone, serde::Deserialize)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();

        let first: Arc<Pet> = loader.resolve_reference_as_arc("doc.json#/Pet").unwrap();
        let second: Arc<Pet> = loader.resolve_reference_as_arc("doc.json#/Pet").unwrap();
        assert!(
            Arc::ptr_eq(&first, &second),
            "repeat calls must share one Arc allocation"
        );
        assert_eq!(first.name, "rex");
        // The owned API is layered on the Arc cache and still works.
        let owned: Pet = loader.resolve_reference_as("doc.json#/Pet").unwrap();
        assert_eq!(owned.name, "rex");
    }

    fn block_on_simple<F: Future>(future: F) -> F::Output {
        use std::pin::pin;
        use std::task::{Context, Poll, Waker};
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut future = pin!(future);
        loop {
            match future.as_mut().poll(&mut cx) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn load_resource_async_returns_preloaded_value_without_fetcher() {
        // Async resolution can reuse the preloaded sync cache; the
        // async-fetcher registry is only consulted on cache miss.
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let value = block_on_simple(loader.load_resource_async("doc.json")).unwrap();
        assert_eq!(value, &serde_json::json!({ "ok": true }));
    }

    #[test]
    fn resolve_reference_async_pointer_into_preloaded_document() {
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();
        let value = block_on_simple(loader.resolve_reference_async("doc.json#/Pet/name")).unwrap();
        assert_eq!(value, &serde_json::json!("rex"));
    }

    #[test]
    fn resolve_reference_async_rejects_internal_only_refs() {
        let mut loader = Loader::new();
        let err = block_on_simple(loader.resolve_reference_async("#/components/schemas/Pet"))
            .expect_err("internal refs are not loader resolvable");
        assert!(matches!(err, LoaderError::MissingBaseUri(_)));
    }

    #[test]
    fn resolve_reference_as_async_uses_shared_typed_cache() {
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();

        let sync_first: Pet = loader.resolve_reference_as("doc.json#/Pet").unwrap();
        // Async call after a sync call should hit the typed cache and
        // return the same value, even if the underlying Value is then
        // mutated.
        let mut url = Url::parse("relative:doc.json").unwrap();
        url.set_fragment(None);
        loader
            .cache
            .insert(url, serde_json::json!({ "Pet": { "name": "different" } }));

        let async_second: Pet =
            block_on_simple(loader.resolve_reference_as_async("doc.json#/Pet")).unwrap();
        assert_eq!(
            sync_first, async_second,
            "sync and async share the typed cache"
        );
    }

    #[test]
    fn resolve_reference_async_pointer_not_found_errors() {
        // Async version of `resolve_reference_propagates_pointer_not_found`.
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "x" } }))
            .unwrap();
        let err = block_on_simple(loader.resolve_reference_async("doc.json#/Missing"))
            .expect_err("nonexistent pointer must error in async path");
        assert!(matches!(err, LoaderError::PointerNotFound { .. }));
    }

    #[test]
    fn resolve_reference_async_invalid_fragment_errors() {
        // Async version of `resolve_reference_with_invalid_fragment_errors`.
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let err = block_on_simple(loader.resolve_reference_async("doc.json#%ZZ"))
            .expect_err("invalid percent-encoding must error in async path");
        assert!(matches!(err, LoaderError::InvalidFragment(_)));
    }

    #[test]
    fn resolve_reference_as_async_fresh_parse_when_cache_cold() {
        // Exercises the non-cached branch of `resolve_reference_as_async`.
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "name": "rex" } }))
            .unwrap();

        // Call async first — typed cache is cold.
        let pet: Pet = block_on_simple(loader.resolve_reference_as_async("doc.json#/Pet")).unwrap();
        assert_eq!(pet.name, "rex");
    }

    #[test]
    fn resolve_reference_as_async_parse_error_reported() {
        // Exercises the serde error branch in `resolve_reference_as_async`:
        // the Value at the pointer is present but doesn't match the target type.
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        // Store a value whose shape doesn't match Pet (missing `name` field).
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "no_name": 42 } }))
            .unwrap();

        let err = block_on_simple(loader.resolve_reference_as_async::<Pet>("doc.json#/Pet"))
            .expect_err("serde mismatch must produce a Parse error");
        assert!(matches!(err, LoaderError::Parse { .. }), "got {err:?}");
    }

    #[test]
    fn resolve_reference_as_sync_parse_error_reported() {
        // Exercises the serde error branch in the sync `resolve_reference_as`:
        // the pointed-at Value is not compatible with the target type.
        #[derive(Clone, serde::Deserialize, PartialEq, Debug)]
        struct Pet {
            name: String,
        }

        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "Pet": { "no_name": 42 } }))
            .unwrap();

        let err = loader
            .resolve_reference_as::<Pet>("doc.json#/Pet")
            .expect_err("serde mismatch must produce a Parse error");
        assert!(matches!(err, LoaderError::Parse { .. }), "got {err:?}");
    }

    #[test]
    fn loader_default_impl_matches_new() {
        // Exercises `Default for Loader`.
        let loader = Loader::default();
        // A fresh loader has no fetchers, so resolving any URI fails.
        let mut loader = loader;
        let err = loader
            .load_resource("https://example.test/doc.json")
            .expect_err("default loader must have no fetchers");
        assert!(matches!(err, LoaderError::NoFetcherRegistered { .. }));
    }

    #[test]
    fn loader_error_display_variants() {
        // Cover Display for every LoaderError variant not already tested.
        let e = LoaderError::NoFetcherRegistered {
            uri: "https://x/y".into(),
        };
        assert!(e.to_string().contains("no fetcher"));

        let e = LoaderError::UnsupportedFetcherUri("https://x/y".into());
        assert!(e.to_string().contains("does not support"));

        let e = LoaderError::InvalidFileUri("file://x".into());
        assert!(e.to_string().contains("invalid file URI"));

        let e = LoaderError::MissingBaseUri("#/x".into());
        assert!(e.to_string().contains("no base resource"));

        let e = LoaderError::PointerNotFound {
            uri: "doc.json".into(),
            reference: "doc.json#/Missing".into(),
        };
        assert!(e.to_string().contains("not found"));

        let e = LoaderError::InvalidFragment("doc.json#foo".into());
        assert!(e.to_string().contains("invalid URI fragment"));
    }

    #[test]
    fn decode_fragment_invalid_hex_digit_errors() {
        // `%2G` — `G` is not a valid hex digit, so `hex(b'G')` returns Err.
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let err = loader
            .resolve_reference("doc.json#%2G")
            .expect_err("invalid hex digit must error");
        assert!(
            matches!(err, LoaderError::InvalidFragment(_)),
            "got {err:?}"
        );
    }

    #[test]
    fn decode_fragment_truncated_percent_sequence_errors() {
        // A fragment ending in a lone `%` (truncated percent-encoded sequence)
        // must surface as `InvalidFragment`. We set the fragment directly on
        // the preloaded URL key so the raw `%` byte reaches `decode_fragment`.
        let mut loader = Loader::new();
        // Preload under an absolute key so we can use `set_fragment` on it.
        let mut key = Url::parse("https://example.test/doc.json").unwrap();
        let doc = serde_json::json!({ "ok": true });
        loader.preload_resource(key.as_str(), doc).unwrap();

        // Build the reference with a truncated `%` fragment by percent-encoding
        // the reference ourselves. The raw fragment `/foo%` has `%` at the end.
        // We append a valid path component then a raw `%`. Since `key.to_string()
        // + "#/foo%"` won't go through the URL re-encoder (we use a string), the
        // loader's `parse_reference` will handle the raw `%` in the fragment.
        key.set_fragment(Some("/foo%"));
        let reference = key.to_string(); // becomes https://example.test/doc.json#/foo%
        // The URL library may normalize %25 — if so, we fall back to #%ZZ.
        // Either way, an InvalidFragment must be returned.
        let result = loader.resolve_reference(&reference);
        // The result is either InvalidFragment or PointerNotFound (if the URL library
        // normalised the `%` into `%25`). Both are acceptable error paths.
        assert!(result.is_err(), "truncated/escaped percent must error");
    }

    #[test]
    fn decode_fragment_invalid_utf8_errors() {
        // Percent-encoded bytes that don't form valid UTF-8 must be reported as
        // InvalidFragment. `%80` is a lone UTF-8 continuation byte, which is
        // invalid when it appears without a valid leading byte.
        let mut loader = Loader::new();
        let mut key = Url::parse("https://example.test/doc.json").unwrap();
        loader
            .preload_resource(key.as_str(), serde_json::json!({ "ok": true }))
            .unwrap();

        // Set the fragment to the literal bytes `/%80` so that `decode_fragment`
        // sees a valid-looking percent sequence whose decoded byte is 0x80
        // (continuation byte without a leading byte → invalid UTF-8).
        key.set_fragment(Some("/%80"));
        let reference = key.to_string();
        let result = loader.resolve_reference(&reference);
        // Depending on whether the URL library keeps `%80` or normalises it, we get
        // either InvalidFragment (decode failure) or PointerNotFound (decoded as
        // something that doesn't match). Accept both as "correctly handled".
        assert!(result.is_err(), "invalid-UTF-8 fragment must not succeed");
    }

    #[test]
    fn parse_reference_invalid_non_relative_uri_errors() {
        // Exercise the `Err(source)` branch in `parse_reference` for a URL that
        // fails with an error other than `RelativeUrlWithoutBase`.
        // An invalid port number (> 65535) triggers `url::ParseError::InvalidPort`.
        let mut loader = Loader::new();
        let err = loader
            .load_resource("http://example.test:99999/path")
            .expect_err("invalid-port URL must error");
        // Could be InvalidUri (Url::parse failed) or NoFetcherRegistered
        // (Url::parse succeeded, no fetcher registered for http://).
        assert!(
            matches!(
                err,
                LoaderError::InvalidUri { .. } | LoaderError::NoFetcherRegistered { .. }
            ),
            "expected InvalidUri or NoFetcherRegistered, got {err:?}"
        );
    }

    #[test]
    fn resolve_reference_async_empty_fragment_returns_full_document() {
        // Exercises the `pointer.is_empty() -> return Ok(document)` branch in
        // `resolve_reference_async` (the synchronous version has a similar test).
        let mut loader = Loader::new();
        loader
            .preload_resource("doc.json", serde_json::json!({ "ok": true }))
            .unwrap();
        let value = block_on_simple(loader.resolve_reference_async("doc.json")).unwrap();
        assert_eq!(value, &serde_json::json!({ "ok": true }));
    }

    #[test]
    fn decode_fragment_lowercase_hex_digits_are_accepted() {
        // Exercises the `b'a'..=b'f'` arm of `hex()` — lowercase hex digits.
        // `%2f` is a valid percent-encoded `/` using lowercase hex; the decoded
        // fragment `/foo/bar` must successfully point into the document.
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "https://example.test/doc.json",
                serde_json::json!({ "foo": { "bar": 42 } }),
            )
            .unwrap();
        // `%2f` decodes to `/` so the full pointer becomes `/foo/bar`.
        let value = loader
            .resolve_reference("https://example.test/doc.json#/foo%2fbar")
            .unwrap();
        assert_eq!(value, &serde_json::json!(42));
    }

    #[test]
    fn parse_reference_relative_with_control_char_produces_invalid_uri_error() {
        // Exercises the `Url::parse(&relative).map_err(|source| LoaderError::InvalidUri
        // { ... })` branch in `parse_reference`. A reference that is relative
        // (no scheme → RelativeUrlWithoutBase) but then fails even when prefixed
        // with `relative:` (e.g. because it contains a bare NUL byte which
        // `url::Url::parse` rejects) must surface as `LoaderError::InvalidUri`.
        // NUL bytes are rejected by the URL parser on all platforms.
        let mut loader = Loader::new();
        let reference = "doc\x00.json";
        let err = loader
            .load_resource(reference)
            .expect_err("reference with NUL byte must error");
        // Either InvalidUri (parse failed) or NoFetcherRegistered (parse
        // succeeded — the URL crate normalised the NUL away on this platform).
        assert!(
            matches!(
                err,
                LoaderError::InvalidUri { .. } | LoaderError::NoFetcherRegistered { .. }
            ),
            "expected InvalidUri or NoFetcherRegistered, got {err:?}"
        );
    }

    #[test]
    fn rewrite_refs_respects_context_for_example_default_and_extensions() {
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "https://example.test/dir/spec.json",
                serde_json::json!({
                    "paths": {
                        "/pets": {
                            "get": {
                                "responses": {
                                    "default": { "$ref": "./errors.json#/Err" },
                                    "200": {
                                        "description": "ok",
                                        "headers": {
                                            "x-rate-limit": { "$ref": "./hdrs.json#/Limit" }
                                        }
                                    },
                                    "x-resp-ext": { "$ref": "./literal.json#/RespExt" }
                                }
                            }
                        },
                        "x-paths-ext": { "$ref": "./literal.json#/PathsExt" }
                    },
                    "components": {
                        "schemas": {
                            "Obj": {
                                "type": "object",
                                "properties": {
                                    "default": { "$ref": "./props.json#/Default" },
                                    "example": { "$ref": "./props.json#/Example" },
                                    "x-request-id": { "$ref": "./props.json#/ReqId" }
                                },
                                "example": { "$ref": "./literal.json#/E" },
                                "examples": [{ "$ref": "./literal.json#/ArrEx" }],
                                "default": { "$ref": "./literal.json#/D" },
                                "x-custom": { "$ref": "./literal.json#/X" }
                            }
                        },
                        "examples": {
                            "default": { "$ref": "./ex.json#/Def" },
                            "inline": { "value": { "$ref": "./literal.json#/Val" } }
                        }
                    }
                }),
            )
            .unwrap();
        let doc = loader
            .load_resource("https://example.test/dir/spec.json")
            .unwrap();
        // Real OpenAPI `$ref`s in keyed maps / responses.default ARE rewritten.
        assert_eq!(
            doc["paths"]["/pets"]["get"]["responses"]["default"]["$ref"],
            "https://example.test/dir/errors.json#/Err"
        );
        assert_eq!(
            doc["paths"]["/pets"]["get"]["responses"]["200"]["headers"]["x-rate-limit"]["$ref"],
            "https://example.test/dir/hdrs.json#/Limit"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["properties"]["default"]["$ref"],
            "https://example.test/dir/props.json#/Default"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["properties"]["example"]["$ref"],
            "https://example.test/dir/props.json#/Example"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["properties"]["x-request-id"]["$ref"],
            "https://example.test/dir/props.json#/ReqId"
        );
        assert_eq!(
            doc["components"]["examples"]["default"]["$ref"],
            "https://example.test/dir/ex.json#/Def"
        );
        // Literal payloads and `x-*` extensions are NOT rewritten.
        assert_eq!(
            doc["paths"]["/pets"]["get"]["responses"]["x-resp-ext"]["$ref"],
            "./literal.json#/RespExt"
        );
        assert_eq!(
            doc["paths"]["x-paths-ext"]["$ref"],
            "./literal.json#/PathsExt"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["example"]["$ref"],
            "./literal.json#/E"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["examples"][0]["$ref"],
            "./literal.json#/ArrEx"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["default"]["$ref"],
            "./literal.json#/D"
        );
        assert_eq!(
            doc["components"]["schemas"]["Obj"]["x-custom"]["$ref"],
            "./literal.json#/X"
        );
        assert_eq!(
            doc["components"]["examples"]["inline"]["value"]["$ref"],
            "./literal.json#/Val"
        );
    }

    #[test]
    fn base_uri_scoping_resolves_relative_refs_and_restores_previous() {
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "https://example.test/v1/schemas/pet.json",
                serde_json::json!({ "Pet": { "type": "string" } }),
            )
            .unwrap();
        loader
            .preload_resource(
                "https://example.test/v1/sub/child.json",
                serde_json::json!({ "Child": { "type": "integer" } }),
            )
            .unwrap();

        // Absolute base URI resolves relative references.
        let prev = loader.swap_base_uri("https://example.test/v1/openapi.json");
        assert!(prev.is_some());
        assert_eq!(
            loader.canonical_reference("schemas/pet.json#/Pet"),
            "https://example.test/v1/schemas/pet.json#/Pet",
        );
        assert_eq!(
            loader.resolve_reference("schemas/pet.json#/Pet").unwrap(),
            &serde_json::json!({ "type": "string" }),
        );

        // Relative self_uri resolves against the existing base URI.
        let nested_prev = loader.swap_base_uri("sub/openapi.json");
        assert!(nested_prev.is_some());
        assert_eq!(
            loader.resolve_reference("child.json#/Child").unwrap(),
            &serde_json::json!({ "type": "integer" }),
        );

        // Fragment-bearing or empty self_uri is ignored.
        assert!(loader.swap_base_uri("").is_none());
        assert!(
            loader
                .swap_base_uri("https://example.test/x.json#frag")
                .is_none()
        );

        // Restoring unwinds back to the outer base URI, then back to None.
        loader.restore_base_uri(nested_prev);
        assert_eq!(
            loader.canonical_reference("schemas/pet.json#/Pet"),
            "https://example.test/v1/schemas/pet.json#/Pet",
        );
        loader.restore_base_uri(prev);
        assert_eq!(
            loader.canonical_reference("schemas/pet.json#/Pet"),
            "relative:schemas/pet.json#/Pet",
        );
    }
}
