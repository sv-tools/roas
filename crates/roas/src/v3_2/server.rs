//! Representing a Server.

use crate::common::helpers::{validate_required_string, validate_unknown_fields};
use crate::v3_2::spec::Spec;
use crate::validation::Options;
use crate::validation::{Context, PushError, ValidateWithContext};
use lazy_regex::regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// An object representing a Server.
///
/// Specification example:
///
/// ```yaml
/// servers:
/// - url: https://{username}.gigantic-server.com:{port}/{basePath}
///   description: The production API server
///   variables:
///     username:
///       # note! no enum here means it is an open value
///       default: demo
///       description: this value is assigned by the service provider, in this example `gigantic-server.com`
///     port:
///       enum:
///         - '8443'
///         - '443'
///       default: '8443'
///     basePath:
///       # open meaning there is the opportunity to use special base paths as assigned by the provider, default is `v2`
///       default: v2
/// ```
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct Server {
    /// **Required** A URL to the target host.
    /// This URL supports Server Variables and MAY be relative,
    /// to indicate that the host location is relative to the location
    /// where the OpenAPI document is being served.
    /// Variable substitutions will be made when a variable is named in {brackets}.
    pub url: String,

    /// Short, human-readable name for this server (added in OAS 3.2).
    /// Useful for UI selection of among multiple servers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// An optional string describing the host designated by the URL.
    /// [CommonMark](https://spec.commonmark.org)  syntax MAY be used for rich text representation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// A map between a variable name and its value.
    /// The value is used for substitution in the server's URL template.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variables: Option<BTreeMap<String, ServerVariable>>,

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

/// An object representing a Server Variable for server URL template substitution.
///
/// Specification example:
///
/// ```yaml
/// enum:
///   - '8443'
///   - '443'
/// default: '8443'
/// description: the port to serve HTTP traffic on
/// ```
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ServerVariable {
    /// An enumeration of string values to be used if the substitution options are from a limited set.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(rename = "enum")]
    pub enum_values: Option<Vec<String>>,

    /// **Required** The default value to use for substitution,
    /// which SHALL be sent if an alternate value is not supplied.
    /// Note this behavior is different than the Schema Object’s treatment of default values,
    /// because in those cases parameter values are optional.
    /// If the enum is defined, the value SHOULD exist in the enum’s values.
    pub default: String,

    /// An optional description for the server variable.
    /// [CommonMark](https://spec.commonmark.org) syntax MAY be used for rich text representation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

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

impl ValidateWithContext<Spec> for Server {
    fn validate_with_context(&self, ctx: &mut Context<Spec>, path: String) {
        validate_unknown_fields(&self.extensions, ctx, &path);
        validate_required_string(&self.url, ctx, format!("{path}.url"));
        let mut defined = BTreeSet::<String>::new();
        if let Some(variables) = &self.variables {
            for (name, variable) in variables {
                variable.validate_with_context(ctx, format!("{path}.variables[{name}]"));
                defined.insert(name.clone());
            }
        }
        // Track placeholders separately so a `{var}` that appears more than
        // once in the URL doesn't get spuriously reported as undefined on
        // its second occurrence.
        let mut used = BTreeSet::<String>::new();
        for (_, [name]) in regex!(r"\{([a-zA-Z0-9.\-_]+)}")
            .captures_iter(&self.url)
            .map(|c| c.extract())
        {
            if !defined.contains(name) {
                ctx.error(
                    path.clone(),
                    format_args!(".url: `{name}` is not defined in `variables`"),
                );
            }
            used.insert(name.to_owned());
        }
        if !ctx.is_option(Options::IgnoreUnusedServerVariables) {
            for name in defined.difference(&used) {
                ctx.error(
                    path.clone(),
                    format_args!(".variables[{name}]: unused in `url`"),
                );
            }
        }
    }
}

impl ValidateWithContext<Spec> for ServerVariable {
    fn validate_with_context(&self, ctx: &mut Context<Spec>, path: String) {
        validate_unknown_fields(&self.extensions, ctx, &path);
        validate_required_string(&self.default, ctx, format!("{path}.default"));
        if let Some(enum_values) = &self.enum_values
            && !enum_values.contains(&self.default)
        {
            ctx.error(
                path,
                format!(
                    ".default: `{}` must be in enum values: {:?}",
                    self.default, enum_values,
                ),
            );
        }
    }
}

// `ServerVariable` is the only v3.2 component whose `MergeWithContext`
// impl lives outside `crates/roas/src/v3_2/merge.rs` — its `default`,
// `enum_values`, and `description` fields are crate-private and not
// reachable from the consolidated merge module. Keep this impl
// alongside the type until those fields are exposed (or until we
// move every component impl into its component file in a future
// reorganization).
impl crate::merge::MergeWithContext for ServerVariable {
    fn merge_with_context(
        &mut self,
        other: Self,
        ctx: &mut crate::merge::MergeContext,
        path: &mut String,
    ) {
        if ctx.errored {
            return;
        }
        use crate::common::merge::{merge_extensions, merge_opt_scalar, merge_required_scalar};
        use crate::merge::ConflictKind;
        merge_opt_scalar(
            &mut self.enum_values,
            other.enum_values,
            ctx,
            path,
            ".enum",
            ConflictKind::ScalarOverridden,
        );
        merge_required_scalar(
            &mut self.default,
            other.default,
            ctx,
            path,
            ".default",
            ConflictKind::RequiredScalarOverridden,
        );
        merge_opt_scalar(
            &mut self.description,
            other.description,
            ctx,
            path,
            ".description",
            ConflictKind::ScalarOverridden,
        );
        merge_extensions(
            &mut self.extensions,
            other.extensions,
            ctx,
            path,
            ".extensions",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::Options;
    use enumset::EnumSet;

    #[test]
    fn test_server_variable_deserialize() {
        assert_eq!(
            serde_json::from_value::<ServerVariable>(serde_json::json!({
                "enum": [
                    "8443",
                    "443"
                ],
                "default": "8443",
                "description": "the port to serve HTTP traffic on"
            }))
            .unwrap(),
            ServerVariable {
                enum_values: Some(vec![String::from("8443"), String::from("443")]),
                default: String::from("8443"),
                description: Some(String::from("the port to serve HTTP traffic on")),
                ..Default::default()
            },
            "deserialize",
        );
    }

    #[test]
    fn test_server_variable_serialize() {
        assert_eq!(
            serde_json::to_value(ServerVariable {
                enum_values: Some(vec![String::from("8443"), String::from("443")]),
                default: String::from("8443"),
                description: Some(String::from("the port to serve HTTP traffic on")),
                ..Default::default()
            })
            .unwrap(),
            serde_json::json!({
                "enum": [
                    "8443",
                    "443"
                ],
                "default": "8443",
                "description": "the port to serve HTTP traffic on"
            }),
            "serialize",
        );
    }

    #[test]
    fn test_server_variable_validate() {
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Default::default());
        ServerVariable {
            enum_values: Some(vec![String::from("8443"), String::from("443")]),
            default: String::from("8443"),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("serverVariable"));
        assert_eq!(ctx.errors.len(), 0, "no errors: {:?}", ctx.errors);

        ServerVariable {
            enum_values: Some(vec![String::from("443")]),
            default: String::from("8443"),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("serverVariable"));
        assert_eq!(ctx.errors.len(), 1, "one error: {:?}", ctx.errors);
        assert_eq!(
            ctx.errors[0],
            "serverVariable.default: `8443` must be in enum values: [\"443\"]",
        );
    }

    #[test]
    fn test_server_serialize() {
        assert_eq!(
            serde_json::to_value(Server {
                url: String::from("https://development.gigantic-server.com/v1"),
                ..Default::default()
            })
            .unwrap(),
            serde_json::json!({
                "url": "https://development.gigantic-server.com/v1",
            }),
            "serialize with url only",
        );

        assert_eq!(
            serde_json::to_value(Server {
                url: String::from("https://development.gigantic-server.com/v1"),
                description: Some(String::from("Development server")),
                ..Default::default()
            })
            .unwrap(),
            serde_json::json!({
                "url": "https://development.gigantic-server.com/v1",
                "description": "Development server",
            }),
            "serialize with url and description",
        );

        assert_eq!(
            serde_json::to_value(Server {
                url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
                description: Some(String::from("Development server")),
                variables: Some({
                    let mut vars = BTreeMap::<String, ServerVariable>::new();
                    vars.insert(
                        String::from("username"),
                        ServerVariable {
                            default: String::from("demo"),
                            description: Some(String::from(
                                "this value is assigned by the service provider, in this example `gigantic-server.com`"
                            )),
                            ..Default::default()
                        },
                    );
                    vars.insert(
                        String::from("port"),
                        ServerVariable {
                            enum_values: Some(vec![String::from("8443"), String::from("443")]),
                            default: String::from("8443"),
                            description: Some(String::from("the port to serve HTTP traffic on")),
                            ..Default::default()
                        },
                    );
                    vars.insert(
                        String::from("basePath"),
                        ServerVariable {
                            default: String::from("v2"),
                            description: Some(String::from(
                                "open meaning there is the opportunity to use special base paths as assigned by the provider, default is `v2`"
                            )),
                            ..Default::default()
                        },
                    );
                    vars
                }),
                ..Default::default()
            })
                .unwrap(),
            serde_json::json!({
                "url": "https://{username}.gigantic-server.com:{port}/{basePath}",
                "description": "Development server",
                "variables": {
                    "username": {
                        "default": "demo",
                        "description": "this value is assigned by the service provider, in this example `gigantic-server.com`"
                    },
                    "port": {
                        "enum": [
                            "8443",
                            "443"
                        ],
                        "default": "8443",
                        "description": "the port to serve HTTP traffic on"
                    },
                    "basePath": {
                        "default": "v2",
                        "description": "open meaning there is the opportunity to use special base paths as assigned by the provider, default is `v2`"
                    }
                }
            }),
            "serialize with url, description and variables",
        );
    }

    #[test]
    fn test_server_deserialize() {
        assert_eq!(
            serde_json::from_value::<Server>(serde_json::json!({
                "url": "https://development.gigantic-server.com/v1",
            }))
            .unwrap(),
            Server {
                url: String::from("https://development.gigantic-server.com/v1"),
                ..Default::default()
            },
            "deserialize with url only",
        );

        assert_eq!(
            serde_json::from_value::<Server>(serde_json::json!({
                "url": "https://development.gigantic-server.com/v1",
                "description": "Development server",
            }))
            .unwrap(),
            Server {
                url: String::from("https://development.gigantic-server.com/v1"),
                description: Some(String::from("Development server")),
                ..Default::default()
            },
            "deserialize with url and description",
        );
        assert_eq!(
            serde_json::from_value::<Server>(serde_json::json!({
                "url": "https://{username}.gigantic-server.com:{port}/{basePath}",
                "description": "Development server",
                "variables": {
                    "username": {
                        "default": "demo",
                        "description": "this value is assigned by the service provider, in this example `gigantic-server.com`"
                    },
                    "port": {
                        "enum": [
                            "8443",
                            "443"
                        ],
                        "default": "8443",
                        "description": "the port to serve HTTP traffic on"
                    },
                    "basePath": {
                        "default": "v2",
                        "description": "open meaning there is the opportunity to use special base paths as assigned by the provider, default is `v2`"
                    }
                }
            })).unwrap(),
            Server {
                url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
                description: Some(String::from("Development server")),
                variables: Some({
                    let mut vars = BTreeMap::<String, ServerVariable>::new();
                    vars.insert(
                        String::from("username"),
                        ServerVariable {
                            default: String::from("demo"),
                            description: Some(String::from(
                                "this value is assigned by the service provider, in this example `gigantic-server.com`"
                            )),
                            ..Default::default()
                        },
                    );
                    vars.insert(
                        String::from("port"),
                        ServerVariable {
                            enum_values: Some(vec![String::from("8443"), String::from("443")]),
                            default: String::from("8443"),
                            description: Some(String::from("the port to serve HTTP traffic on")),
                            ..Default::default()
                        },
                    );
                    vars.insert(
                        String::from("basePath"),
                        ServerVariable {
                            default: String::from("v2"),
                            description: Some(String::from(
                                "open meaning there is the opportunity to use special base paths as assigned by the provider, default is `v2`"
                            )),
                            ..Default::default()
                        },
                    );
                    vars
                }),
                ..Default::default()
            },
            "deserialize with url, description and variables",
        );
    }

    #[test]
    fn test_server_validate() {
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Default::default());
        Server {
            url: String::from("https://development.gigantic-server.com/v1"),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert_eq!(ctx.errors.len(), 0, "no errors: {:?}", ctx.errors);

        Server {
            url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert_eq!(ctx.errors.len(), 3, "3 errors: {:?}", ctx.errors);

        ctx = Context::new(&spec, Default::default());
        Server {
            url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
            variables: Some({
                let mut vars = BTreeMap::<String, ServerVariable>::new();
                vars.insert(
                    String::from("username"),
                    ServerVariable {
                        default: String::from("demo"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("port"),
                    ServerVariable {
                        default: String::from("8443"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("basePath"),
                    ServerVariable {
                        default: String::from("v2"),
                        ..Default::default()
                    },
                );
                vars
            }),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert_eq!(
            ctx.errors.len(),
            0,
            "all variables are defined: {:?}",
            ctx.errors
        );

        Server {
            url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
            variables: Some({
                let mut vars = BTreeMap::<String, ServerVariable>::new();
                vars.insert(
                    String::from("username"),
                    ServerVariable {
                        default: String::from("demo"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("port"),
                    ServerVariable {
                        default: String::from("8443"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("basePath"),
                    ServerVariable {
                        default: String::from("v2"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("foo"),
                    ServerVariable {
                        default: String::from("bar"),
                        ..Default::default()
                    },
                );
                vars
            }),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert_eq!(ctx.errors.len(), 1, "with used variable: {:?}", ctx.errors);

        ctx = Context::new(&spec, EnumSet::only(Options::IgnoreUnusedServerVariables));
        Server {
            url: String::from("https://{username}.gigantic-server.com:{port}/{basePath}"),
            variables: Some({
                let mut vars = BTreeMap::<String, ServerVariable>::new();
                vars.insert(
                    String::from("username"),
                    ServerVariable {
                        default: String::from("demo"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("port"),
                    ServerVariable {
                        default: String::from("8443"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("basePath"),
                    ServerVariable {
                        default: String::from("v2"),
                        ..Default::default()
                    },
                );
                vars.insert(
                    String::from("foo"),
                    ServerVariable {
                        default: String::from("bar"),
                        ..Default::default()
                    },
                );
                vars
            }),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert_eq!(
            ctx.errors.len(),
            0,
            "ignore used variable: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn repeated_placeholder_in_url_does_not_false_undefined() {
        // A `{var}` that appears more than once in the URL must resolve
        // each time without the second occurrence being flagged as
        // undefined.
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        Server {
            url: "https://{host}/{host}".to_owned(),
            variables: Some({
                let mut vars = BTreeMap::new();
                vars.insert(
                    String::from("host"),
                    ServerVariable {
                        default: String::from("api.example.com"),
                        ..Default::default()
                    },
                );
                vars
            }),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        assert!(
            ctx.errors.is_empty(),
            "no errors expected for repeated placeholder: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn unused_variables_reported_in_deterministic_sorted_order() {
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        Server {
            url: "https://example.com".to_owned(),
            variables: Some(BTreeMap::from([
                (
                    String::from("zeta"),
                    ServerVariable {
                        default: String::from("z"),
                        ..Default::default()
                    },
                ),
                (
                    String::from("alpha"),
                    ServerVariable {
                        default: String::from("a"),
                        ..Default::default()
                    },
                ),
                (
                    String::from("mid"),
                    ServerVariable {
                        default: String::from("m"),
                        ..Default::default()
                    },
                ),
            ])),
            ..Default::default()
        }
        .validate_with_context(&mut ctx, String::from("server"));
        let rendered: Vec<String> = ctx.errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            rendered,
            vec![
                "server.variables[alpha]: unused in `url`",
                "server.variables[mid]: unused in `url`",
                "server.variables[zeta]: unused in `url`",
            ]
        );
    }

    #[test]
    fn name_round_trip() {
        // OAS 3.2: Server.name is an optional human-readable identifier.
        let v = serde_json::json!({
            "url": "https://api.example.com",
            "name": "Production",
            "description": "Prod API"
        });
        let s: Server = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(s.name.as_deref(), Some("Production"));
        assert_eq!(serde_json::to_value(&s).unwrap(), v);
    }

    #[test]
    fn server_variable_omits_none_description_on_serialize() {
        let var = ServerVariable {
            default: String::from("8443"),
            description: None,
            ..Default::default()
        };
        let value = serde_json::to_value(&var).unwrap();
        assert_eq!(value, serde_json::json!({ "default": "8443" }));
    }
}
