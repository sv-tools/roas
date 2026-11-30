//! Following document-local `$ref`s, and saying what happened.
//!
//! Every AsyncAPI version lets a `$ref` stand in for an object, and a
//! validator has to know more than "did that work": an external
//! reference with a usable fragment is fine and simply unresolvable
//! here, a dangling one is a document bug, a cycle is a different bug,
//! and a pointer at a place the resolver for that kind does not hand
//! back an object from is neither. [`Resolution`] carries that
//! distinction so each version module reports it the same way.
//!
//! Pointer syntax lives in [`pointer`](crate::common::pointer); this
//! module is about what the pointers *mean*.

use crate::common::pointer;
use crate::common::reference::RefOr;
use crate::validation::Context;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;

/// What resolving a reference inside one document turned out to be.
///
/// Returned by [`RefOr::get_item`] and by the `resolve_*` methods on
/// each version's `Document`.
/// Resolution is document-local: a chain of `$ref`s is followed as far
/// as it stays in the document it started in, and no other document is
/// ever loaded. The variants tell apart the ways that can end, because
/// only some of them are the document's fault — see
/// [`problem`](Resolution::problem).
///
/// The enum is `#[non_exhaustive]`: match with a wildcard arm, or use
/// [`found`](Resolution::found) when only the object matters.
///
/// Two resolutions are equal when they are the same variant and, for
/// [`Found`](Resolution::Found), the objects compare equal.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
#[must_use]
pub enum Resolution<'a, T> {
    /// Resolved to a concrete object in this document — the inline
    /// item itself, or the object at the end of a chain of `$ref`s.
    Found(&'a T),
    /// The chain ends in another document (`./other.yaml#/…`), or at a
    /// place in this one that the resolver for this kind does not hand
    /// back an object from.
    ///
    /// `Opaque` does not mean "external": the second case is a pointer
    /// inside this document. A suitably shaped `x-` extension is one
    /// such place. So is a spot that holds only a reference of its
    /// own, such as a v3 operation's `channel`
    /// (`#/operations/<name>/channel`) or an entry of its `messages`
    /// (`#/operations/<name>/messages/0`) — unless the reference there
    /// ends at something that is not of this kind, which is
    /// [`WrongKind`](Resolution::WrongKind).
    ///
    /// It can also be a place where the typed model does hold an object
    /// of this kind and the resolver still does not follow a pointer to
    /// it. A v3 operation's inline `reply`
    /// (`#/operations/<name>/reply`) is one: replies are resolved
    /// through `#/components/replies/…` only, as the v3 `Document`'s
    /// `ResolveReference<OperationReply>` implementation documents.
    ///
    /// In every case nothing is handed back, and
    /// [`problem`](Resolution::problem) is `None`.
    ///
    /// A reference the resolver follows — the one given, or an alias it
    /// looks up — that leads into another document is `Opaque` only
    /// when its fragment is a JSON Pointer; otherwise it is
    /// [`Unrecognized`](Resolution::Unrecognized).
    Opaque,
    /// A local pointer that names nothing: a dangling reference.
    ///
    /// Where it points is judged first. A pointer into a location that
    /// belongs to another kind is
    /// [`WrongKind`](Resolution::WrongKind) whether or not anything is
    /// there.
    Missing,
    /// The chain revisits a pointer it already followed.
    Cycle,
    /// Not a usable pointer: an empty reference, malformed escapes, or
    /// a fragment that is not a JSON Pointer at all — in this document
    /// or, since it shows without fetching anything, in another one.
    ///
    /// It is said of a reference the resolver follows — the one given,
    /// or an alias it looks up.
    Unrecognized,
    /// A pointer at a location the document itself declares to be some
    /// *other* kind of object — a server where a channel belongs, say —
    /// or at a value that cannot be read as this kind at all.
    ///
    /// The location decides before its contents do: a pointer into
    /// another kind's location — `#/components/schemas/<name>` where a
    /// message belongs — is `WrongKind` even when nothing is there, not
    /// [`Missing`](Resolution::Missing).
    ///
    /// Distinct from [`Opaque`](Resolution::Opaque): there nothing
    /// shows the target to be anything but this kind — it is in another
    /// document, or at a place the resolver for this kind does not hand
    /// back an object from; here the target is shown not to be one.
    WrongKind,
}

// By hand: a `Resolution` holds a `&T`, so it can be cloned whatever
// `T` is, and a derive would ask for `T: Clone`. Deliberately not
// `Copy`: the enum is `#[non_exhaustive]`, and `Copy` would hold every
// later variant to it.
impl<T> Clone for Resolution<'_, T> {
    fn clone(&self) -> Self {
        match self {
            Resolution::Found(item) => Resolution::Found(item),
            Resolution::Opaque => Resolution::Opaque,
            Resolution::Missing => Resolution::Missing,
            Resolution::Cycle => Resolution::Cycle,
            Resolution::Unrecognized => Resolution::Unrecognized,
            Resolution::WrongKind => Resolution::WrongKind,
        }
    }
}

impl<'a, T> Resolution<'a, T> {
    #[must_use]
    pub fn found(self) -> Option<&'a T> {
        match self {
            Resolution::Found(item) => Some(item),
            _ => None,
        }
    }

    /// Why this reference is a document bug, if it is one, phrased to
    /// follow the reference it describes (`"names nothing in this
    /// document"`).
    ///
    /// `None` means it resolved, left the document, or ended at a place
    /// the resolver for this kind does not hand back an object from —
    /// none of which the document is at fault for.
    #[must_use]
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Resolution::Found(_) | Resolution::Opaque => None,
            Resolution::Missing => Some("names nothing in this document"),
            Resolution::Cycle => Some("is part of a reference cycle"),
            Resolution::Unrecognized => Some("is not a usable JSON Pointer"),
            Resolution::WrongKind => Some("does not point at an object of the expected kind"),
        }
    }
}

/// What kind of object a modelled type is, as its kind is spelled in a
/// pointer.
///
/// Lets a reference be judged wherever the model holds one — a `$ref`
/// in `info.tags` names a tag, whatever else it may resolve to — rather
/// than only where some check was written by hand.
///
/// `None` where the type is not one kind: bindings are declared under
/// four different names depending on what they bind.
pub(crate) trait Kind {
    const KIND: Option<&'static str>;
}

/// Implement [`Kind`] for a version's modelled types.
macro_rules! kinds {
    ($( $ty:ty => $kind:expr ),+ $(,)?) => {
        $(
            impl $crate::common::resolve::Kind for $ty {
                const KIND: Option<&'static str> = $kind;
            }
        )+
    };
}
pub(crate) use kinds;

/// Report a reference that names something other than the kind its
/// position calls for.
///
/// Existence is [`check_names_something`]'s business; this adds only
/// what knowing the kind reveals, and defers to any check that has
/// already spoken about the same reference.
pub(crate) fn check_names_kind<T>(ctx: &mut Context, reference: &str, expected: &str)
where
    T: DeserializeOwned,
{
    let (Some(local), Some(document)) = (reference.strip_prefix('#'), ctx.document()) else {
        return;
    };
    // A pointer that is not one, or that names nothing, is reported as
    // such rather than as the wrong kind.
    let Some(path) = pointer::tokens(local) else {
        return;
    };
    if !wrong_kind::<T>(document, &path, expected) {
        return;
    }
    if !ctx.has_error_at_field("$ref") {
        ctx.error_field(
            "$ref",
            format!("`{reference}` does not point at an object of the expected kind"),
        );
    }
}

/// Which AsyncAPI major version a document declares.
///
/// Only the handful of fields whose meaning changed between v2 and v3
/// turn on this — `security` holds Security Requirement objects in v2.6,
/// but `SecurityScheme` objects in v3.x.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpecVersion {
    V2,
    V3,
}

fn spec_version(root: &serde_json::Value) -> SpecVersion {
    match root.get("asyncapi").and_then(serde_json::Value::as_str) {
        Some(version) if version.starts_with("2.") => SpecVersion::V2,
        _ => SpecVersion::V3,
    }
}

/// Whether a pointer, judged by where it lands, names something other
/// than `expected`.
fn wrong_kind<T>(root: &serde_json::Value, path: &[String], expected: &str) -> bool
where
    T: DeserializeOwned,
{
    let version = spec_version(root);
    if names_something_else(path, expected, version) {
        return true;
    }
    // Nothing there, or nothing this document can say about what is
    // there: either way, not a question of kind.
    let Some(target) = pointer::walk(root, path) else {
        return false;
    };
    let Some((terminal, target)) = follow_json(root, path, target) else {
        return false;
    };
    // Where a chain ends is as much a position as where it starts: an
    // alias reached through an unmodelled location has only its far end
    // to be judged by.
    if names_something_else(&terminal, expected, version) {
        return true;
    }
    // A schema may be `true` or `false`, which no struct deserializes.
    if target.is_boolean() && expected == "schemas" {
        return false;
    }
    serde_json::from_value::<T>(target.clone()).is_err()
}

/// The object kinds an AsyncAPI document declares, as they are spelled
/// in a pointer — the union across versions, since a name that is not a
/// kind in one of them simply never appears in its pointers.
const KINDS: &[&str] = &[
    "servers",
    "channels",
    "operations",
    "messages",
    "schemas",
    "securitySchemes",
    "serverVariables",
    "parameters",
    "correlationIds",
    "replies",
    "replyAddresses",
    "externalDocs",
    "tags",
    "operationTraits",
    "messageTraits",
    "serverBindings",
    "channelBindings",
    "operationBindings",
    "messageBindings",
];

/// The root fields that hold exactly one object of a fixed kind, none
/// of which is ever a referenceable component. A pointer at one of
/// these names that object and nothing else.
const SINGLETONS: &[&str] = &["info", "asyncapi", "id", "defaultContentType"];

/// Whether a pointer names something the document has already declared
/// to be other than the kind expected here.
///
/// Three shapes qualify, and none of them can be settled by looking at
/// the JSON: what is wrong with them is *where they are*.
///
/// A **container** — the document itself, `#/components`, or a whole
/// map such as `#/channels` — holds objects rather than being one.
/// These are the cases structural deserialization gets wrong most
/// readily, since a map of channels is quite happy to read as a channel
/// whose every field is absent.
///
/// A **singleton** such as `#/info` is that object however plausibly
/// its JSON reads as something else.
///
/// An **entry of another map** — `#/servers/prod` where a channel
/// belongs.
///
/// What a token names, given where in the document it sits.
#[derive(Clone, Copy)]
enum Role<'a> {
    /// A map or list whose entries are of this kind — `None` where the
    /// kind depends on context, as `traits` does.
    Collection(Option<&'a str>),
    /// One object of this kind.
    Object(Option<&'a str>),
    /// A key or index in the collection named just before it.
    Entry(Option<&'a str>),
    /// One object of this kind, or a list of them: draft-07's `items`
    /// is either, and which one it is shows in what follows it.
    Either(&'a str),
    /// Something this crate does not model as holding objects, so
    /// nothing below it can be judged by position.
    Opaque,
}

/// The members that hold modelled objects, outside `components` where
/// every member is a map of its own kind.
///
/// Anything absent is [`Role::Opaque`]: v2.6's `publish`, a binding's
/// contents, a schema's `default`. Inference stops there rather than
/// guessing, which is the point of listing these at all.
const MEMBERS: &[(&str, Role<'static>)] = &[
    // Schemas, wherever a schema hangs off another.
    ("properties", Role::Collection(Some("schemas"))),
    ("patternProperties", Role::Collection(Some("schemas"))),
    ("definitions", Role::Collection(Some("schemas"))),
    ("allOf", Role::Collection(Some("schemas"))),
    ("anyOf", Role::Collection(Some("schemas"))),
    ("oneOf", Role::Collection(Some("schemas"))),
    ("dependencies", Role::Collection(Some("schemas"))),
    ("items", Role::Either("schemas")),
    ("additionalItems", Role::Object(Some("schemas"))),
    ("additionalProperties", Role::Object(Some("schemas"))),
    ("propertyNames", Role::Object(Some("schemas"))),
    ("contains", Role::Object(Some("schemas"))),
    ("not", Role::Object(Some("schemas"))),
    ("if", Role::Object(Some("schemas"))),
    ("then", Role::Object(Some("schemas"))),
    ("else", Role::Object(Some("schemas"))),
    ("payload", Role::Object(Some("schemas"))),
    ("headers", Role::Object(Some("schemas"))),
    // The rest of the model.
    ("variables", Role::Collection(Some("serverVariables"))),
    ("messages", Role::Collection(Some("messages"))),
    ("parameters", Role::Collection(Some("parameters"))),
    ("tags", Role::Collection(Some("tags"))),
    ("servers", Role::Collection(Some("servers"))),
    ("channel", Role::Object(Some("channels"))),
    ("correlationId", Role::Object(Some("correlationIds"))),
    ("externalDocs", Role::Object(Some("externalDocs"))),
    ("reply", Role::Object(Some("replies"))),
];

/// The members whose meaning depends on what holds them (or on the
/// AsyncAPI major version).
///
/// A message's traits are message traits and a channel's bindings are
/// channel bindings; v2.6 names a channel's operations after what they
/// do and stores Security Requirement objects (not `SecurityScheme`s)
/// under `security`; and `oneOf` holds messages under a message but
/// schemas under a schema. None of that can be read off the member's
/// own name, which is why these are settled before [`MEMBERS`].
fn member_within<'a>(parent: Option<&str>, member: &str, version: SpecVersion) -> Option<Role<'a>> {
    Some(match (parent?, member) {
        ("messages" | "messageTraits", "traits") => Role::Collection(Some("messageTraits")),
        ("operations" | "operationTraits", "traits") => Role::Collection(Some("operationTraits")),
        ("servers", "bindings") => Role::Object(Some("serverBindings")),
        ("channels", "bindings") => Role::Object(Some("channelBindings")),
        ("operations" | "operationTraits", "bindings") => Role::Object(Some("operationBindings")),
        ("messages" | "messageTraits", "bindings") => Role::Object(Some("messageBindings")),
        ("replies", "address") => Role::Object(Some("replyAddresses")),
        // v3 MultiFormatSchema.schema and v2.6 Parameter.schema both carry a schema.
        ("schemas" | "parameters", "schema") => Role::Object(Some("schemas")),
        // v3.x `security` lists SecurityScheme objects (or `$ref`s to them);
        // v2.6 `security` lists Security Requirement objects (`{ scheme: [scopes] }`).
        ("servers" | "operations" | "operationTraits", "security") => match version {
            SpecVersion::V2 => Role::Collection(Some("securityRequirements")),
            SpecVersion::V3 => Role::Collection(Some("securitySchemes")),
        },
        // v2.6 keeps a channel's two operations under the names of what
        // they do, and lets an operation carry several messages.
        ("channels", "publish" | "subscribe") => Role::Object(Some("operations")),
        ("operations" | "operationTraits", "message") => Role::Object(Some("messages")),
        ("messages" | "messageTraits", "oneOf") => Role::Collection(Some("messages")),
        _ => return None,
    })
}

/// The role of a token, given the role of the one before it.
fn role_after<'a>(previous: Role<'a>, token: &'a str, version: SpecVersion) -> Role<'a> {
    let parent = match previous {
        // A key is whatever its collection holds.
        Role::Collection(kind) => return Role::Entry(kind),
        Role::Opaque | Role::Entry(None) => return Role::Opaque,
        // Either form of `items`: an index makes it the list, anything
        // else makes it the one schema and this a member of it.
        Role::Either(kind) if pointer::array_index(token).is_some() => {
            return Role::Entry(Some(kind));
        }
        Role::Either(kind) => Some(kind),
        Role::Object(kind) | Role::Entry(kind) => kind,
    };
    // A v2.6 Security Requirement Object maps arbitrary scheme names to
    // scope lists, so none of its keys name modelled objects.
    if parent == Some("securityRequirements") {
        return Role::Opaque;
    }
    // Under `components` every member is a map of the kind it is named
    // for; elsewhere the model says.
    if parent == Some("components") && KINDS.contains(&token) {
        return Role::Collection(Some(token));
    }
    // An extension's contents are the extension's business.
    if token.starts_with("x-") {
        return Role::Opaque;
    }
    // Some members mean different things in different places.
    if let Some(role) = member_within(parent, token, version) {
        return role;
    }
    MEMBERS
        .iter()
        .find(|(name, _)| *name == token)
        .map_or(Role::Opaque, |(_, role)| *role)
}

/// Only the document's own structure declares a kind.
///
/// Each token gets a role from the one before it — a map, an object, a
/// key in a map, or something unmodelled — and the last one says what
/// the pointer names. A pointer that starts outside the structure
/// (`#/x-store/messages/c`) or passes through an extension has no role
/// to speak of, and is judged on what it finds instead.
fn names_something_else(path: &[String], expected: &str, version: SpecVersion) -> bool {
    let Some(role) = role_of(path, version) else {
        return false;
    };
    match role {
        // A map is not one of the objects in it, and the document as a
        // whole is not an object at all.
        Role::Collection(_) => true,
        // A pointer stopping at `items` names the one-schema form.
        Role::Either(kind) => kind != expected,
        Role::Entry(Some(kind)) | Role::Object(Some(kind)) => kind != expected,
        Role::Entry(None) | Role::Object(None) | Role::Opaque => false,
    }
}

/// The role of a pointer's last token, or `None` where the pointer
/// starts outside anything this crate models.
fn role_of(path: &[String], version: SpecVersion) -> Option<Role<'_>> {
    let Some(first) = path.first() else {
        // The document itself: a container of everything.
        return Some(Role::Collection(None));
    };
    let mut role = match first.as_str() {
        "components" => Role::Object(Some("components")),
        // The root maps are named for what they hold.
        kind if KINDS.contains(&kind) => Role::Collection(Some(kind)),
        // A singleton is its own kind, which no reference names — a
        // pointer at `#/info` is the Info object and nothing else.
        single if SINGLETONS.contains(&single) => Role::Object(Some(single)),
        _ => return None,
    };
    for token in &path[1..] {
        role = role_after(role, token, version);
    }
    Some(role)
}

/// Decide what an unresolved local pointer *is*, by walking the
/// document as plain JSON.
///
/// Outcomes, in order of how much the document is at fault. A pointer
/// at something the document declares to be a *different* kind — or at
/// a container of objects rather than an object — is [`WrongKind`]. So is one whose target cannot be read as a `T` at
/// all — a scalar `x-` extension used as a message, say. One that lands
/// on JSON that *does* read as a `T` is [`Opaque`]: `$ref` may name
/// anything, so a message-shaped `x-` extension is a legal target this
/// crate simply does not model as its own object. One that lands
/// nowhere is [`Missing`].
///
/// The `T` check is deliberately a shape check, not an equality one:
/// these models normalize numbers and keep unknown keys alongside
/// `x-` extensions, so demanding an exact round-trip would reject
/// legitimate targets.
///
/// [`WrongKind`]: Resolution::WrongKind
/// [`Opaque`]: Resolution::Opaque
/// [`Missing`]: Resolution::Missing
pub(crate) fn classify_unresolved<'a, D, T>(
    document: &D,
    local_pointer: &str,
    expected_kind: &str,
) -> Resolution<'a, T>
where
    D: Serialize,
    T: DeserializeOwned,
{
    let Some(path) = pointer::tokens(local_pointer) else {
        return Resolution::Unrecognized;
    };
    // Serializing a document model cannot fail; falling back to `null`
    // keeps that from needing a branch, and leaves every pointer naming
    // nothing if it somehow does.
    let snapshot = serde_json::to_value(document).unwrap_or_default();
    let version = spec_version(&snapshot);
    // Position first: the document says what lives under
    // `#/components/schemas/…`, whether or not that particular key is
    // there, so naming one where a channel belongs is a kind error
    // rather than a missing one.
    if names_something_else(&path, expected_kind, version) {
        return Resolution::WrongKind;
    }
    if pointer::walk(&snapshot, &path).is_none() {
        return Resolution::Missing;
    }
    // The same judgement every other reference gets: what is there,
    // where the pointer says it should be, and where any chain from it
    // ends up.
    if wrong_kind::<T>(&snapshot, &path, expected_kind) {
        return Resolution::WrongKind;
    }
    Resolution::Opaque
}

/// What a reference resolves to, as plain JSON.
///
/// For the few checks that constrain the *target* rather than the
/// reference — v2.6's headers must describe an object, whether they say
/// so inline or name a schema that does. `None` where the answer is not
/// in this document.
#[cfg(feature = "v2_6")]
pub(crate) fn resolved(ctx: &Context, reference: &str) -> Option<serde_json::Value> {
    let local = reference.strip_prefix('#')?;
    let document = ctx.document()?;
    let target = pointer::walk(document, &pointer::tokens(local)?)?;
    follow_json(document, &[], target).map(|(_, value)| value.clone())
}

/// Follow a chain of Reference Objects through plain JSON, reporting
/// where the chain ends as well as what is there.
///
/// `None` where there is nothing more this document can say: the chain
/// leaves for another document, loops, or leads nowhere — each of which
/// some other check reports, and none of which says anything about the
/// kind.
fn follow_json<'v>(
    root: &'v serde_json::Value,
    at: &[String],
    start: &'v serde_json::Value,
) -> Option<(Vec<String>, &'v serde_json::Value)> {
    let mut current = start;
    let mut terminal = at.to_vec();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    while let Some(reference) = current.get("$ref").and_then(serde_json::Value::as_str) {
        let local = reference.strip_prefix('#')?;
        if !seen.insert(local.to_owned()) {
            return None;
        }
        let path = pointer::tokens(local)?;
        current = pointer::walk(root, &path)?;
        terminal = path;
    }
    Some((terminal, current))
}

/// Follow a chain of `RefOr` entries to the object at its end.
///
/// `lookup` maps a pointer's decoded tokens to the next entry, which is
/// what differs between kinds — messages live in one map, servers in
/// another, and some versions allow both a root and a components map.
/// Everything else — external termini, cycles, malformed pointers, and
/// the fallback for unmodeled locations — is the same everywhere and
/// lives here.
pub(crate) fn follow<'a, D, T, S, F>(
    document: &D,
    start: impl Into<Step<'a, T>>,
    expected_kind: &str,
    lookup: F,
) -> Resolution<'a, T>
where
    D: Serialize,
    T: DeserializeOwned + 'a,
    S: Into<Step<'a, T>>,
    F: Fn(&[String]) -> Option<S>,
{
    follow_tracked(document, Vec::new(), start, expected_kind, lookup).1
}

/// One place a chain can land, as a kind's lookup reports it.
///
/// Most lookups hand back a `&RefOr<T>`, which converts. The others
/// are where the model holds something else at a place a pointer can
/// name: a v2.6 channel item carries its `$ref` as a field, and a v3
/// schema component may be a boolean or another format's schema.
pub(crate) enum Step<'a, T> {
    /// An object of this kind: the chain ends here.
    Item(&'a T),
    /// A `$ref`, as written, to follow.
    Reference(&'a str),
    /// Something the resolver for this kind does not hand back an
    /// object from: the chain ends here with
    /// [`Opaque`](Resolution::Opaque).
    #[cfg_attr(
        not(any(feature = "v3_0", feature = "v3_1", feature = "v2_6")),
        allow(dead_code)
    )]
    Opaque,
}

impl<'a, T> From<&'a RefOr<T>> for Step<'a, T> {
    fn from(entry: &'a RefOr<T>) -> Self {
        match entry {
            RefOr::Item(item) => Step::Item(item),
            RefOr::Reference(reference) => Step::Reference(&reference.reference),
        }
    }
}

/// How a chain ended, before anything is judged about the document.
enum End<'a, T> {
    Found(&'a T),
    Opaque,
    Unrecognized,
    Cycle,
    /// A local pointer that the lookup has nothing for.
    Unresolved(&'a str),
}

/// A walked chain: where it ended, how, and the last `$ref` followed.
struct Chain<'a, T> {
    at: Terminus,
    end: End<'a, T>,
    last: Option<&'a str>,
}

/// The one walk every resolver here is built on.
///
/// [`follow_tracked`] turns the ending into a [`Resolution`], judging
/// an unresolved pointer against the document only then;
/// [`last_reference`] reads off the last `$ref` and judges nothing.
fn chain<'a, T, S, F>(start_path: Vec<String>, start: Step<'a, T>, lookup: F) -> Chain<'a, T>
where
    T: 'a,
    S: Into<Step<'a, T>>,
    F: Fn(&[String]) -> Option<S>,
{
    let mut step = start;
    let mut at = Terminus {
        resource: String::new(),
        at: start_path,
    };
    let mut last = None;
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    loop {
        let reference = match step {
            Step::Item(item) => {
                return Chain {
                    at,
                    end: End::Found(item),
                    last,
                };
            }
            Step::Opaque => {
                return Chain {
                    at,
                    end: End::Opaque,
                    last,
                };
            }
            Step::Reference(reference) => reference,
        };
        last = Some(reference);
        let Some(local) = reference.strip_prefix('#') else {
            // The chain ends in another document, and *that* is the
            // identity of what it found. An empty reference is no
            // pointer at all.
            return match Terminus::parse(reference).filter(|_| !reference.is_empty()) {
                Some(terminus) => Chain {
                    at: terminus,
                    end: End::Opaque,
                    last,
                },
                None => Chain {
                    at,
                    end: End::Unrecognized,
                    last,
                },
            };
        };
        if !seen.insert(local) {
            return Chain {
                at,
                end: End::Cycle,
                last,
            };
        }
        let Some(path) = pointer::tokens(local) else {
            return Chain {
                at,
                end: End::Unrecognized,
                last,
            };
        };
        let next = lookup(&path);
        at = Terminus {
            resource: String::new(),
            at: path,
        };
        match next {
            Some(next) => step = next.into(),
            None => {
                return Chain {
                    at,
                    end: End::Unresolved(local),
                    last,
                };
            }
        }
    }
}

/// The last `$ref` a chain starting at `entry` follows, for
/// [`ResolveReference::resolved_reference`](crate::common::reference::ResolveReference::resolved_reference):
/// `None` for an inline item.
///
/// The same walk as [`follow_tracked`], with the same lookup, so the
/// two cannot disagree; nothing about the document is judged, so it
/// costs no serialization.
pub(crate) fn last_reference<'a, T, S, F>(
    entry: impl Into<Step<'a, T>>,
    lookup: F,
) -> Option<&'a str>
where
    T: 'a,
    S: Into<Step<'a, T>>,
    F: Fn(&[String]) -> Option<S>,
{
    chain(Vec::new(), entry.into(), lookup).last
}

/// [`last_reference`], starting from a bare reference.
#[cfg(any(feature = "v3_0", feature = "v3_1"))]
pub(crate) fn last_reference_from<'a, T, S, F>(
    start: &'a crate::common::reference::Reference,
    lookup: F,
) -> &'a str
where
    T: 'a,
    S: Into<Step<'a, T>>,
    F: Fn(&[String]) -> Option<S>,
{
    chain(Vec::new(), Step::Reference(&start.reference), lookup)
        .last
        .unwrap_or(&start.reference)
}

/// Where a chain ended, as an identity two references can be compared
/// by.
///
/// A chain that leaves the document still has one: `./channels.yaml#/user`
/// names a channel as definitely as `#/channels/user` does, and a
/// message of *that* channel is `./channels.yaml#/user/messages/m`. A
/// caller comparing a message against its channel needs the resource as
/// well as the pointer, or every split document looks mismatched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Terminus {
    /// The document the chain ended in — empty for this one.
    pub(crate) resource: String,
    /// The pointer within that document, as decoded tokens.
    pub(crate) at: Vec<String>,
}

impl Terminus {
    /// Split a reference as written into the resource it names and the
    /// pointer within it.
    ///
    /// The resource is normalized so that spellings which resolve
    /// alike compare alike: `./channels.yaml` and `channels.yaml` name
    /// the same file, and every reference in a document resolves
    /// against the same base, so removing dot-segments is enough to
    /// tell them apart from genuinely different resources.
    ///
    /// `None` when the fragment is not a usable JSON Pointer.
    pub(crate) fn parse(reference: &str) -> Option<Self> {
        let (resource, fragment) = match reference.split_once('#') {
            Some((resource, fragment)) => (resource, fragment),
            None => (reference, ""),
        };
        Some(Self {
            resource: remove_dot_segments(resource),
            at: pointer::tokens(fragment)?,
        })
    }

    /// The key `other` names, when it names an entry of this object's
    /// `field` map — this terminus with `/<field>/<key>` on the end, in
    /// the same document, and nothing else.
    ///
    /// Only v3 compares references this way; v2.6 keys its channels by
    /// address and has no equivalent relationship.
    #[cfg(any(feature = "v3_0", feature = "v3_1", test))]
    pub(crate) fn child_key<'o>(&self, field: &str, other: &'o Self) -> Option<&'o String> {
        if self.resource != other.resource {
            return None;
        }
        let (prefix, tail) = other.at.split_at(other.at.len().checked_sub(2)?);
        match tail {
            [map, key] if prefix == self.at && map == field => Some(key),
            _ => None,
        }
    }
}

impl std::fmt::Display for Terminus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#", self.resource)?;
        for token in &self.at {
            write!(f, "/{}", token.replace('~', "~0").replace('/', "~1"))?;
        }
        Ok(())
    }
}

/// Normalize a reference's percent-encoding, per
/// [RFC 3986 §6.2.2](https://www.rfc-editor.org/rfc/rfc3986#section-6.2.2):
/// decode octets that stand for unreserved characters, and case-normalize
/// the escapes that remain.
///
/// A reserved character stays encoded, `%2F` above all: decoding it
/// would turn one segment into two.
fn normalize_percent_encoding(reference: &str) -> String {
    let bytes = reference.as_bytes();
    let mut out = String::with_capacity(reference.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| reference.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok().map(|byte| (hex, byte)));
        match escape {
            Some((_, byte))
                if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') =>
            {
                out.push(char::from(byte));
                i += 3;
            }
            Some((hex, _)) => {
                out.push('%');
                out.push_str(&hex.to_ascii_uppercase());
                i += 3;
            }
            None => {
                let ch = reference[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Length of a leading RFC 3986 §3.1 scheme including its `:`, if present.
fn scheme_len(input: &str) -> Option<usize> {
    let colon = input.find(':')?;
    let scheme = &input[..colon];
    let mut bytes = scheme.bytes();
    if !bytes.next()?.is_ascii_alphabetic() {
        return None;
    }
    bytes
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        .then_some(colon + 1)
}

/// Lower-case the parts of a reference that are case-insensitive, per
/// [RFC 3986 §6.2.2.1](https://www.rfc-editor.org/rfc/rfc3986#section-6.2.2.1):
/// the scheme and the host, and nothing else.
///
/// Userinfo is left alone — a password is not a hostname — as are the
/// path and query, which are case-sensitive.
fn normalize_case(prefix: &str) -> String {
    let Some((scheme, authority)) = prefix.split_once("//") else {
        // No authority: whatever is here is a scheme, or nothing.
        return prefix.to_ascii_lowercase();
    };
    let host = match authority.split_once('@') {
        Some((userinfo, host)) => format!("{userinfo}@{}", host.to_ascii_lowercase()),
        None => authority.to_ascii_lowercase(),
    };
    format!("{}//{host}", scheme.to_ascii_lowercase())
}

/// Remove dot-segments from a URI reference's path, in the spirit of
/// [RFC 3986 §5.2.4](https://www.rfc-editor.org/rfc/rfc3986#section-5.2.4).
///
/// Only `.` and `..` segments are touched, and only in the path: a
/// scheme, authority, or query is left as written, being already in
/// comparable form — a slash inside a query is not a path separator.
/// An empty segment is a segment, so `a//b.yaml` and `a/b.yaml` are
/// different paths, though `..` removes one like any other.
///
/// A `..` that cannot be resolved is kept rather than dropped, so two
/// references that climb equally far still compare alike. §5.2.4
/// discards those, but it is defined for a path already merged onto a
/// base, and these references have none.
fn remove_dot_segments(reference: &str) -> String {
    // Unreserved characters are decoded first: `%2E` *is* a `.`, and so
    // makes a dot-segment.
    let normalized = normalize_percent_encoding(reference);
    let reference = normalized.as_str();
    // A query is not a path, however many slashes it contains.
    let (before_query, query) = match reference.find('?') {
        Some(cut) => reference.split_at(cut),
        None => (reference, ""),
    };
    let scheme_end = scheme_len(before_query).unwrap_or(0);
    let after_scheme = &before_query[scheme_end..];
    let path_start = if let Some(authority_and_path) = after_scheme.strip_prefix("//") {
        let authority_start = scheme_end + 2;
        authority_and_path
            .find('/')
            .map_or(before_query.len(), |offset| authority_start + offset)
    } else {
        scheme_end
    };
    let (prefix, path) = before_query.split_at(path_start);
    let prefix = normalize_case(prefix);
    if path.is_empty() {
        return format!("{prefix}{query}");
    }

    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    let mut segments = path.strip_prefix('/').unwrap_or(path).split('/').peekable();
    while let Some(segment) = segments.next() {
        let last = segments.peek().is_none();
        match segment {
            "." | ".." => {
                if segment == ".." {
                    match out.last() {
                        // An empty segment is a segment, and `..`
                        // removes it like any other.
                        Some(&previous) if previous != ".." => {
                            out.pop();
                        }
                        // Climbing past the start: kept where there is
                        // no base to climb through.
                        _ if !absolute => out.push(".."),
                        _ => {}
                    }
                }
                // `a/.` and `a/..` name directories, so they end in a
                // separator even though the segment itself is gone.
                if last {
                    out.push("");
                }
            }
            segment => out.push(segment),
        }
    }

    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    normalized.push_str(&out.join("/"));
    // A relative path that normalizes away is the current *directory*,
    // which is not the current document.
    if normalized.is_empty() {
        normalized.push_str("./");
    }
    format!("{prefix}{normalized}{query}")
}

/// [`follow`], reporting *where* the chain ended as well as what it
/// found.
///
/// The terminal path is the pointer that produced the last entry, which
/// is not the one the caller started from: `#/channels/alias` where
/// `alias` is a `$ref` to `#/channels/real` ends at `real`. A caller
/// that keys anything off the target — "is this message one of *that*
/// channel's?" — has to key it off the terminus, or every alias looks
/// like a mismatch.
///
/// `start_path` is where `start` itself was found, and is the answer
/// when the chain does not move.
pub(crate) fn follow_tracked<'a, D, T, S, F>(
    document: &D,
    start_path: Vec<String>,
    start: impl Into<Step<'a, T>>,
    expected_kind: &str,
    lookup: F,
) -> (Terminus, Resolution<'a, T>)
where
    D: Serialize,
    T: DeserializeOwned + 'a,
    S: Into<Step<'a, T>>,
    F: Fn(&[String]) -> Option<S>,
{
    let Chain { at, end, .. } = chain(start_path, start.into(), lookup);
    let resolution = match end {
        End::Found(item) => Resolution::Found(item),
        End::Opaque => Resolution::Opaque,
        End::Unrecognized => Resolution::Unrecognized,
        End::Cycle => Resolution::Cycle,
        End::Unresolved(local) => classify_unresolved(document, local, expected_kind),
    };
    (at, resolution)
}

/// Check that a reference names something, wherever it sits.
///
/// This is the one check every reference in the document gets, because
/// it runs from [`Reference`](crate::common::reference::Reference)'s own
/// validation — the model already walks each of them, at the right
/// path, and nothing but a modelled reference is ever looked at. It
/// answers only what it can see structurally: a pointer that names
/// nothing, or a chain that loops.
///
/// It stays quiet where a check that knows what the reference is *for*
/// has already spoken, so the specific message survives.
pub(crate) fn check_names_something(ctx: &mut Context, reference: &str) {
    // External references land in a document this crate cannot see,
    // and an empty one is reported for being empty.
    let (Some(local), Some(document)) = (reference.strip_prefix('#'), ctx.document()) else {
        return;
    };
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut pointer = local.to_owned();
    let problem = loop {
        if !seen.insert(pointer.clone()) {
            break "is part of a reference cycle";
        }
        match walk_as_written(document, &pointer) {
            Walk::Missing => break "names nothing in this document",
            Walk::Unrecognized => break "is not a usable JSON Pointer",
            // Keep following while the target is itself a reference,
            // which is how a cycle shows up.
            Walk::Landed(target) => match target.get("$ref").and_then(serde_json::Value::as_str) {
                Some(next) => match next.strip_prefix('#') {
                    Some(next) => pointer = next.to_owned(),
                    None => return,
                },
                None => return,
            },
        }
    };
    if !ctx.has_error_at_field("$ref") {
        ctx.error_field("$ref", format!("`{reference}` {problem}"));
    }
}

/// Where a structural walk ended.
enum Walk<'v> {
    Landed(&'v serde_json::Value),
    Missing,
    Unrecognized,
}

/// Walk a pointer over the document exactly as written.
///
/// A JSON Pointer does not dereference as it walks
/// ([RFC 6901 §4](https://www.rfc-editor.org/rfc/rfc6901#section-4)):
/// `#/channels/c/publish` names what is written beside a `$ref` in `c`,
/// not what that `$ref` points at, and `#/components/tags/alias/name`
/// names nothing at all when `alias` is only a Reference Object. Only a
/// pointer that lands *on* such an object gets to follow it, which the
/// caller does.
fn walk_as_written<'v>(root: &'v serde_json::Value, pointer: &str) -> Walk<'v> {
    let Some(tokens) = pointer::tokens(pointer) else {
        return Walk::Unrecognized;
    };
    let mut current = root;
    for token in &tokens {
        let next = match current {
            serde_json::Value::Object(map) => map.get(token),
            serde_json::Value::Array(items) => {
                pointer::array_index(token).and_then(|index| items.get(index))
            }
            _ => None,
        };
        match next {
            Some(value) => current = value,
            None => return Walk::Missing,
        }
    }
    Walk::Landed(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::reference::Reference;
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Demo {
        name: String,
    }

    #[derive(Serialize)]
    struct Doc {
        entries: BTreeMap<String, RefOr<Demo>>,
        #[serde(rename = "x-extra")]
        extra: serde_json::Value,
        #[serde(rename = "x-scalar")]
        scalar: serde_json::Value,
        #[serde(rename = "x-outward")]
        outward: serde_json::Value,
        #[serde(rename = "x-loop")]
        looping: serde_json::Value,
    }

    fn reference(target: &str) -> RefOr<Demo> {
        RefOr::Reference(Reference {
            reference: target.to_owned(),
        })
    }

    fn document() -> Doc {
        let mut entries = BTreeMap::new();
        entries.insert(
            "real".to_owned(),
            RefOr::Item(Demo {
                name: "real".to_owned(),
            }),
        );
        entries.insert("alias".to_owned(), reference("#/entries/real"));
        entries.insert("hop".to_owned(), reference("#/entries/alias"));
        entries.insert("loop-a".to_owned(), reference("#/entries/loop-b"));
        entries.insert("loop-b".to_owned(), reference("#/entries/loop-a"));
        entries.insert(
            "outside".to_owned(),
            reference("./other.yaml#/entries/real"),
        );
        entries.insert("ghost".to_owned(), reference("#/entries/nope"));
        entries.insert("unmodeled".to_owned(), reference("#/x-extra"));
        entries.insert("malformed".to_owned(), reference("#/entries/bad~2escape"));
        // Empty is neither external nor a pointer.
        entries.insert("empty".to_owned(), reference(""));
        Doc {
            entries,
            extra: serde_json::json!({ "name": "shared" }),
            scalar: serde_json::json!("not an object"),
            outward: serde_json::json!({ "$ref": "./other.yaml#/entries/real" }),
            looping: serde_json::json!({ "$ref": "#/x-loop" }),
        }
    }

    fn resolve<'a>(doc: &'a Doc, entry: &'a RefOr<Demo>) -> Resolution<'a, Demo> {
        follow(doc, entry, "entries", |path| match path {
            [entries, key] if entries == "entries" => doc.entries.get(key),
            _ => None,
        })
    }

    #[test]
    fn follows_a_chain_to_its_object() {
        let doc = document();
        let resolved = resolve(&doc, &doc.entries["hop"])
            .found()
            .expect("resolves");
        assert_eq!(resolved.name, "real");

        // An inline entry resolves to itself.
        assert!(resolve(&doc, &doc.entries["real"]).found().is_some());
    }

    #[test]
    fn a_resolution_clones_whatever_it_points_at() {
        // `Demo` is not `Clone`; a `Resolution` of one is, since all
        // it holds is a reference.
        let demo = Demo {
            name: "real".to_owned(),
        };
        for resolution in [
            Resolution::Found(&demo),
            Resolution::Opaque,
            Resolution::Missing,
            Resolution::Cycle,
            Resolution::Unrecognized,
            Resolution::WrongKind,
        ] {
            assert_eq!(resolution.clone(), resolution);
        }
        // The clone is of the reference, not of the object.
        let found = Resolution::Found(&demo);
        let cloned = found.clone();
        assert!(std::ptr::eq(
            cloned.found().expect("found"),
            found.found().expect("found")
        ));
    }

    #[test]
    fn an_external_reference_is_opaque_only_with_a_usable_fragment() {
        let doc = document();
        for (target, usable) in [
            ("./other.yaml#/entries/real", true),
            ("./other.yaml", true),
            ("./other.yaml#bad", false),
            ("o.yaml#/a~2", false),
            ("o.yaml#/%zz", false),
            ("http://e.com/x.json#frag", false),
        ] {
            let entry = reference(target);
            let resolution = resolve(&doc, &entry);
            let expected = if usable {
                Resolution::Opaque
            } else {
                Resolution::Unrecognized
            };
            assert_eq!(resolution, expected, "`{target}`");
        }
    }

    #[test]
    fn each_outcome_is_told_apart() {
        let doc = document();
        for (key, problem) in [
            ("ghost", Some("names nothing in this document")),
            ("loop-a", Some("is part of a reference cycle")),
            ("malformed", Some("is not a usable JSON Pointer")),
            ("empty", Some("is not a usable JSON Pointer")),
            // Neither of these is the document's fault.
            ("outside", None),
            ("unmodeled", None),
        ] {
            assert_eq!(
                resolve(&doc, &doc.entries[key]).problem(),
                problem,
                "entry `{key}`",
            );
        }
    }

    #[test]
    fn an_unmodeled_but_real_location_is_opaque_not_found() {
        let doc = document();
        // The pointer lands on real JSON, so it is legal — but this
        // lookup does not model it, so there is nothing to hand back.
        let resolution = resolve(&doc, &doc.entries["unmodeled"]);
        assert!(matches!(resolution, Resolution::Opaque));
        assert!(resolution.found().is_none());
    }

    #[test]
    fn a_target_that_cannot_be_the_expected_kind_is_wrong_not_opaque() {
        let doc = document();
        // Shaped like a `Demo`, so naming it is legal even though this
        // crate does not model the location as one.
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/x-extra", "entries"),
            Resolution::Opaque
        ));
        // Not shaped like one at all.
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/x-scalar", "entries"),
            Resolution::WrongKind
        ));
        // A root singleton is what the document says it is, however
        // its JSON happens to read.
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/info", "entries"),
            Resolution::WrongKind
        ));

        // A target that is itself a Reference Object is followed, not
        // judged: what it leads to is what matters, and where that is
        // another document or a loop there is nothing to judge at all.
        for pointer in ["/x-outward", "/x-loop"] {
            assert_eq!(
                classify_unresolved::<_, Demo>(&doc, pointer, "entries").problem(),
                None,
                "{pointer}",
            );
        }
    }

    #[test]
    fn a_resource_keeps_everything_but_its_dot_segments() {
        for (written, resource) in [
            ("dir/./spec.yaml?v=1", "dir/spec.yaml?v=1"),
            ("./dir/", "dir/"),
            ("dir/sub/../", "dir/"),
            ("/a/b/../c", "/a/c"),
            ("/../a", "/a"),
            ("", ""),
            // An empty segment is a segment, not a typo — though
            // `..` removes one like any other.
            ("a//b.yaml", "a//b.yaml"),
            ("a//../b.yaml", "a/b.yaml"),
            // A query is not a path, however many slashes it holds.
            ("http://host?x=/a/../b", "http://host?x=/a/../b"),
            // Scheme and host are case-insensitive; nothing else is.
            ("HTTP://EXAMPLE.COM/A.yaml", "http://example.com/A.yaml"),
            (
                "http://User:Pass@EXAMPLE.com/a",
                "http://User:Pass@example.com/a",
            ),
            // An unreserved octet decodes; a reserved one does not.
            ("a/%62.yaml", "a/b.yaml"),
            ("a%2Fb.yaml", "a%2Fb.yaml"),
            ("a/%2e%2e/b.yaml", "b.yaml"),
            ("http://host/a/../b?q=/x/../y", "http://host/b?q=/x/../y"),
            // The current directory is not the current document.
            ("././", "./"),
            ("./", "./"),
            (".", "./"),
        ] {
            assert_eq!(
                Terminus::parse(written).expect("a resource").resource,
                resource,
                "{written}",
            );
        }
    }

    #[test]
    fn a_terminus_is_a_resource_and_a_pointer() {
        let local = Terminus::parse("#/channels/user").expect("a pointer");
        assert_eq!(local.resource, "");
        assert_eq!(local.to_string(), "#/channels/user");

        // A whole document, with no fragment at all.
        let whole = Terminus::parse("./other.yaml").expect("a resource");
        assert!(whole.at.is_empty());
        assert_eq!(whole.to_string(), "other.yaml#");

        // Spellings that resolve alike compare alike.
        for spelling in [
            "./channels.yaml",
            "channels.yaml",
            "a/../channels.yaml",
            "././channels.yaml",
        ] {
            assert_eq!(
                Terminus::parse(spelling).expect("a resource").resource,
                "channels.yaml",
                "{spelling}",
            );
        }
        // …and ones that do not, do not.
        for spelling in [
            "../channels.yaml",
            "/channels.yaml",
            "other.yaml",
            "channels.yaml/",
            "a//channels.yaml",
        ] {
            assert_ne!(
                Terminus::parse(spelling).expect("a resource").resource,
                "channels.yaml",
                "{spelling}",
            );
        }
        assert_eq!(
            Terminus::parse("https://example.com/a/../b/spec.yaml#/c")
                .expect("a resource")
                .resource,
            "https://example.com/b/spec.yaml",
        );

        // A message of a channel over there is named over there.
        let channel = Terminus::parse("./channels.yaml#/user").expect("a pointer");
        let message = Terminus::parse("channels.yaml#/user/messages/signup").expect("a pointer");
        assert_eq!(
            channel.child_key("messages", &message).map(String::as_str),
            Some("signup"),
        );
        // The same pointer in *this* document is a different object.
        let here = Terminus::parse("#/user/messages/signup").expect("a pointer");
        assert!(channel.child_key("messages", &here).is_none());

        // A fragment that is not a pointer is not a terminus.
        assert!(Terminus::parse("./other.yaml#bad").is_none());
    }

    #[test]
    fn a_chain_reports_where_it_ended_not_where_it_began() {
        let doc = document();
        let start = pointer::tokens("/entries/hop").expect("a pointer");
        let lookup = |path: &[String]| match path {
            [entries, key] if entries == "entries" => doc.entries.get(key),
            _ => None,
        };
        let (terminal, resolution) =
            follow_tracked(&doc, start, &doc.entries["hop"], "entries", lookup);
        assert_eq!(
            terminal.to_string(),
            "#/entries/real",
            "hop -> alias -> real"
        );
        assert!(resolution.found().is_some());

        // A chain that leaves the map ends at the pointer that took it
        // there, not at the entry that pointed.
        let start = pointer::tokens("/entries/unmodeled").expect("a pointer");
        let (terminal, resolution) =
            follow_tracked(&doc, start, &doc.entries["unmodeled"], "entries", lookup);
        assert_eq!(terminal.to_string(), "#/x-extra");
        assert!(matches!(resolution, Resolution::Opaque));

        // An entry that is already an object ends where it started.
        let start = pointer::tokens("/entries/real").expect("a pointer");
        let (terminal, _) = follow_tracked(&doc, start, &doc.entries["real"], "entries", |_| {
            None::<&RefOr<Demo>>
        });
        assert_eq!(terminal.to_string(), "#/entries/real");
    }

    #[test]
    fn classify_separates_dangling_from_unmodeled_and_malformed() {
        let doc = document();
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/x-extra", "entries"),
            Resolution::Opaque
        ));
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/nothing/here", "entries"),
            Resolution::Missing
        ));
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/bad~2escape", "entries"),
            Resolution::Unrecognized
        ));
        // A pointer into a different declared kind is the document's
        // own contradiction.
        assert!(matches!(
            classify_unresolved::<_, Demo>(&doc, "/servers/prod", "channels"),
            Resolution::WrongKind
        ));
    }

    #[test]
    fn normalize_preserves_utf8_and_rfc3986_schemes() {
        // Multi-byte UTF-8 characters must not be corrupted into Latin-1.
        assert_eq!(
            Terminus::parse("./café/a/../spec.yaml#/c")
                .expect("a terminus")
                .resource,
            "café/spec.yaml",
        );
        assert_eq!(
            Terminus::parse("./日本語/%61/../spec.yaml#/c")
                .expect("a terminus")
                .resource,
            "日本語/spec.yaml",
        );
        // `%+a` is not a valid percent-escape and stays untouched.
        assert_eq!(
            Terminus::parse("./a%+a.yaml#/c")
                .expect("a terminus")
                .resource,
            "a%+a.yaml",
        );
        // A colon inside a relative path segment is not a URI scheme.
        assert_eq!(
            Terminus::parse("Dir/A:b/../c.yaml#/m")
                .expect("a terminus")
                .resource,
            "Dir/c.yaml",
        );
        assert_eq!(
            Terminus::parse("Dir/A:b://x/../c.yaml#/m")
                .expect("a terminus")
                .resource,
            "Dir/A:b://c.yaml",
        );
        // Non-alpha / empty scheme prefixes before `:` are not schemes.
        assert_eq!(
            Terminus::parse("./a:b/../c.yaml#/m")
                .expect("a terminus")
                .resource,
            "c.yaml",
        );
        assert_eq!(
            Terminus::parse("1a:b/../c.yaml#/m")
                .expect("a terminus")
                .resource,
            "c.yaml",
        );
        assert_eq!(
            Terminus::parse(":a/../c.yaml#/m")
                .expect("a terminus")
                .resource,
            "c.yaml",
        );
        // Scheme-relative authority lowercases host and resolves dot-segments.
        assert_eq!(
            Terminus::parse("//Example.COM:8080/a/../B.yaml#/m")
                .expect("a terminus")
                .resource,
            "//example.com:8080/B.yaml",
        );
        // Real RFC 3986 schemes still lowercase their scheme/host.
        assert_eq!(
            Terminus::parse("HTTPS://Example.COM/a/../B.yaml#/m")
                .expect("a terminus")
                .resource,
            "https://example.com/B.yaml",
        );
        assert_eq!(
            Terminus::parse("URN:Example:a/b/../C#/m")
                .expect("a terminus")
                .resource,
            "urn:Example:a/C",
        );
    }

    #[test]
    fn object_kind_distinguishes_reply_address_and_nested_schemas() {
        let path = |p: &str| pointer::tokens(p).expect("pointer");
        // Channel.address is a string, not a replyAddresses object, so it is
        // opaque to kind inference (judged by JSON shape instead).
        assert!(!names_something_else(
            &path("/channels/c/address"),
            "schemas",
            SpecVersion::V3,
        ));
        assert!(!names_something_else(
            &path("/channels/c/address"),
            "replyAddresses",
            SpecVersion::V3,
        ));
        // OperationReply.address IS a replyAddresses object.
        assert!(!names_something_else(
            &path("/operations/op/reply/address"),
            "replyAddresses",
            SpecVersion::V3,
        ));
        assert!(names_something_else(
            &path("/operations/op/reply/address"),
            "schemas",
            SpecVersion::V3,
        ));
        assert!(!names_something_else(
            &path("/components/replies/r/address"),
            "replyAddresses",
            SpecVersion::V3,
        ));
        assert!(names_something_else(
            &path("/components/replies/r/address"),
            "messages",
            SpecVersion::V3,
        ));
        // MultiFormatSchema.schema and Parameter.schema ARE schemas.
        for schema_path in [
            "/components/schemas/mf/schema",
            "/components/schemas/mf/schema/properties/id",
            "/components/parameters/p/schema",
        ] {
            assert!(!names_something_else(
                &path(schema_path),
                "schemas",
                SpecVersion::V3
            ));
            assert!(names_something_else(
                &path(schema_path),
                "messages",
                SpecVersion::V3
            ));
        }
    }

    #[test]
    fn security_classification_depends_on_asyncapi_major_version() {
        let path = |p: &str| pointer::tokens(p).expect("pointer");

        // In v2.6, `security` holds Security Requirement objects
        // (`{ schemeName: [scopes] }`), never `SecurityScheme` objects.
        for sec_path in [
            "/servers/prod/security",
            "/servers/prod/security/0",
            "/channels/orders/publish/security/0",
            "/channels/orders/subscribe/security/0",
            "/components/operationTraits/auth/security/0",
        ] {
            assert!(
                names_something_else(&path(sec_path), "securitySchemes", SpecVersion::V2),
                "v2.6 `{sec_path}` must not be treated as a SecurityScheme"
            );
            assert!(
                names_something_else(&path(sec_path), "schemas", SpecVersion::V2),
                "v2.6 `{sec_path}` must not be treated as a Schema"
            );
        }
        // Arbitrary scheme keys under a v2.6 Security Requirement (even one
        // named `payload`) are opaque rather than modelled objects.
        assert!(!names_something_else(
            &path("/servers/prod/security/0/payload"),
            "messages",
            SpecVersion::V2,
        ));
        // v2.6 `components.securitySchemes` still holds `SecurityScheme`s.
        assert!(!names_something_else(
            &path("/components/securitySchemes/apiKey"),
            "securitySchemes",
            SpecVersion::V2,
        ));

        // In v3.x, `security` entries ARE `SecurityScheme` objects.
        for sec_path in [
            "/servers/prod/security/0",
            "/operations/send/security/0",
            "/components/operationTraits/auth/security/0",
        ] {
            assert!(
                !names_something_else(&path(sec_path), "securitySchemes", SpecVersion::V3),
                "v3.x `{sec_path}` should be recognized as a SecurityScheme"
            );
            assert!(
                names_something_else(&path(sec_path), "schemas", SpecVersion::V3),
                "v3.x `{sec_path}` should reject non-SecurityScheme expectations"
            );
        }
        // The `security` list itself is still a collection, not a single scheme.
        assert!(names_something_else(
            &path("/servers/prod/security"),
            "securitySchemes",
            SpecVersion::V3,
        ));
    }

    #[cfg(feature = "v2_6")]
    #[test]
    fn v2_6_security_requirement_is_wrong_kind_for_security_scheme_ref() {
        use crate::v2_6::{Document, RefOr, SecurityScheme};

        let doc: Document = serde_json::from_value(serde_json::json!({
            "asyncapi": "2.6.0",
            "info": { "title": "T", "version": "1" },
            "servers": {
                "prod": {
                    "url": "broker.example.com",
                    "protocol": "kafka",
                    "security": [{ "apiKey": [] }]
                }
            },
            "channels": {},
            "components": {
                "securitySchemes": {
                    "apiKey": { "type": "userPassword" },
                    "fromReq": { "$ref": "#/servers/prod/security/0" },
                    "fromMissingReq": { "$ref": "#/servers/prod/security/9" }
                }
            }
        }))
        .expect("valid v2.6 doc");
        let schemes = &doc
            .components
            .as_ref()
            .expect("components")
            .security_schemes;
        assert!(matches!(
            RefOr::<SecurityScheme>::get_item(&schemes["fromReq"], &doc),
            Resolution::WrongKind
        ));
        assert!(matches!(
            RefOr::<SecurityScheme>::get_item(&schemes["fromMissingReq"], &doc),
            Resolution::WrongKind
        ));
        assert!(
            RefOr::<SecurityScheme>::get_item(&schemes["apiKey"], &doc)
                .found()
                .is_some()
        );
    }

    #[cfg(feature = "v3_0")]
    #[test]
    fn v3_0_server_security_entry_still_classifies_as_security_scheme() {
        use crate::v3_0::{Document, SecurityScheme};

        let doc: Document = serde_json::from_value(serde_json::json!({
            "asyncapi": "3.0.0",
            "info": { "title": "T", "version": "1" },
            "servers": {
                "prod": {
                    "host": "broker.example.com",
                    "protocol": "kafka",
                    "security": [{ "type": "userPassword" }]
                }
            }
        }))
        .expect("valid v3.0 doc");
        assert!(matches!(
            classify_unresolved::<_, SecurityScheme>(
                &doc,
                "/servers/prod/security/0",
                "securitySchemes"
            ),
            Resolution::Opaque
        ));
        assert!(matches!(
            classify_unresolved::<_, SecurityScheme>(
                &doc,
                "/servers/prod/security/9",
                "securitySchemes"
            ),
            Resolution::Missing
        ));
        assert!(matches!(
            classify_unresolved::<_, SecurityScheme>(&doc, "/servers/prod/security/0", "schemas"),
            Resolution::WrongKind
        ));
    }
}
