use serde_json::{json, Map, Value};
use syn::{GenericArgument, PathArguments};

use crate::ast::{ConditionSpec, Model, Role, Scope};
use crate::resolve::WiringDecision;

/// Machine-readable bean contract exported by a library crate. Applications
/// import this file to wire cross-crate dependencies and to plan cross-crate
/// AOP (trait method signatures, per-bean definition builders, typed
/// factories and conditions all travel in schema 2).
pub fn render(
    model: &Model,
    module_name: &str,
    package_name: Option<&str>,
    decisions: &[WiringDecision],
) -> String {
    let mut definition_builders: Vec<Value> = Vec::new();
    let beans: Vec<Value> = model
        .beans
        .iter()
        .enumerate()
        .map(|(index, bean)| {
            let traits: Vec<Value> = bean
                .traits
                .iter()
                .filter_map(|trait_use| {
                    let trait_model = model.traits.get(&trait_use.name)?;
                    if !trait_model.public {
                        return None;
                    }
                    let mut entry = Map::new();
                    entry.insert("name".into(), json!(trait_use.name));
                    entry.insert("path".into(), json!(crate_relative_path(&trait_model.path)));
                    entry.insert("proxy_supported".into(), json!(trait_use.proxy_supported));
                    if trait_use.proxy_supported {
                        // Cross-crate AOP pairs advices against these
                        // signatures; without them (schema 1) an imported
                        // bean cannot be advised.
                        let methods: Vec<Value> = trait_model
                            .methods
                            .iter()
                            .map(|method| {
                                let params: Vec<String> = method
                                    .sig
                                    .inputs
                                    .iter()
                                    .filter_map(|input| match input {
                                        syn::FnArg::Typed(pat_type) => {
                                            Some(relative_type_string(&pat_type.ty))
                                        }
                                        syn::FnArg::Receiver(_) => None,
                                    })
                                    .collect();
                                // `result` keeps the full return type so the
                                // importing crate can rebuild pass-through
                                // signatures; `result_inner` is the
                                // `SpringResult<T>` payload used for pairing
                                // validations.
                                let output = match &method.sig.output {
                                    syn::ReturnType::Default => Value::Null,
                                    syn::ReturnType::Type(_, output) => {
                                        json!(relative_type_string(output))
                                    }
                                };
                                json!({
                                    "name": method.sig.ident.to_string(),
                                    "params": params,
                                    "spring_result": method.is_spring_result,
                                    "result": output,
                                    "result_inner": method
                                        .spring_result_inner
                                        .as_ref()
                                        .map(relative_type_string),
                                    "is_async": method.is_async,
                                })
                            })
                            .collect();
                        entry.insert("methods".into(), json!(methods));
                    }
                    Some(Value::Object(entry))
                })
                .collect();
            let proxyable = bean.public
                && traits.iter().any(|trait_value| {
                    trait_value
                        .get("proxy_supported")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });

            let type_path = crate_relative_path(&bean.type_path);
            let effective_path = if bean.proxied {
                format!("{module_name}::{}", bean.effective_type_name)
            } else {
                type_path.clone()
            };
            let role = match bean.role {
                Role::Component => "component",
                Role::Service => "service",
                Role::Repository => "repository",
                Role::Controller => "controller",
                Role::Configuration => "configuration",
                Role::Aspect => "aspect",
            };
            let scope = match bean.scope {
                Scope::Singleton => "singleton",
                Scope::Prototype => "prototype",
            };
            let wiring: Vec<Value> = decisions
                .iter()
                .filter(|decision| decision.owner == bean.name.as_str())
                .map(|decision| {
                    json!({
                        "owner": decision.owner,
                        "site": decision.site,
                        "requested": decision.requested,
                        "candidates": decision.candidates,
                        "selected": decision.selected,
                        "reason": decision.reason,
                    })
                })
                .collect();

            let mut entry = Map::new();
            entry.insert("name".into(), json!(bean.name));
            entry.insert("struct_name".into(), json!(bean.struct_name));
            entry.insert("type_path".into(), json!(type_path));
            entry.insert("effective_path".into(), json!(effective_path));
            entry.insert("role".into(), json!(role));
            entry.insert("scope".into(), json!(scope));
            entry.insert("lazy".into(), json!(bean.lazy));
            entry.insert("primary".into(), json!(bean.primary));
            entry.insert("public".into(), json!(bean.public));
            entry.insert("proxied".into(), json!(bean.proxied));
            entry.insert("dependencies".into(), json!(bean.dependencies));
            entry.insert("config_keys".into(), json!(bean.config_keys));
            entry.insert("traits".into(), json!(traits));
            entry.insert(
                "accessor".into(),
                json!(format!(
                    "{module_name}::get_{}",
                    crate::ast::snake_case(&bean.name)
                )),
            );
            entry.insert("source".into(), json!(bean.source.location()));
            // Definition builders are index-aligned with this beans array:
            // position `index` is `definition_builders[index]`.
            definition_builders.insert(
                index,
                json!(format!("{module_name}::__spring_definition_{index}")),
            );
            if proxyable {
                entry.insert(
                    "typed_factory".into(),
                    json!(format!("{module_name}::__spring_typed_factory_{index}")),
                );
                if bean.pre_destroy.is_some() {
                    entry.insert(
                        "destroy_fn".into(),
                        json!(format!("{module_name}::__spring_typed_destroy_{index}")),
                    );
                }
            }
            if let Some(condition) = &bean.condition {
                entry.insert("condition".into(), condition_json(condition));
            }
            if !wiring.is_empty() {
                entry.insert("wiring".into(), json!(wiring));
            }
            Value::Object(entry)
        })
        .collect();

    let document = json!({
        "schema": 2,
        "generator": "cargo-spring",
        "package": package_name.unwrap_or_default(),
        "module": module_name,
        "definitions_path": format!("{module_name}::definitions"),
        "definition_builders": definition_builders,
        "beans": beans,
    });

    serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string())
}

fn crate_relative_path(path: &syn::Path) -> String {
    path.segments
        .iter()
        .filter(|segment| segment.ident != "crate")
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Serializes a signature type for cross-crate consumption: `crate::`-rooted
/// paths become crate-relative (the importer re-qualifies them with the
/// library alias), everything else stays absolute as the library resolved it.
fn relative_type_string(ty: &syn::Type) -> String {
    let mut normalized = ty.clone();
    strip_crate_root(&mut normalized);
    let tokens = normalized;
    quote::quote!(#tokens).to_string()
}

fn strip_crate_root(ty: &mut syn::Type) {
    match ty {
        syn::Type::Path(type_path) if type_path.qself.is_none() => {
            if type_path.path.leading_colon.is_none()
                && type_path.path.segments.len() > 1
                && type_path.path.segments[0].ident == "crate"
            {
                let relative: syn::punctuated::Punctuated<syn::PathSegment, _> =
                    type_path.path.segments.iter().skip(1).cloned().collect();
                type_path.path.segments = relative;
            }
            for segment in type_path.path.segments.iter_mut() {
                if let PathArguments::AngleBracketed(arguments) = &mut segment.arguments {
                    for argument in arguments.args.iter_mut() {
                        if let GenericArgument::Type(inner) = argument {
                            strip_crate_root(inner);
                        }
                    }
                }
            }
        }
        syn::Type::Reference(reference) => strip_crate_root(&mut reference.elem),
        _ => {}
    }
}

fn condition_json(spec: &ConditionSpec) -> Value {
    match spec {
        ConditionSpec::Property { key, value } => json!({
            "kind": "property",
            "key": key,
            "value": value,
        }),
        ConditionSpec::Bean { target } => json!({"kind": "bean", "target": target}),
        ConditionSpec::MissingBean { target } => {
            json!({"kind": "missing_bean", "target": target})
        }
        ConditionSpec::SingleBean { target } => {
            json!({"kind": "single_bean", "target": target})
        }
        ConditionSpec::Profile { profiles } => json!({"kind": "profile", "profiles": profiles}),
        ConditionSpec::All(conditions) => json!({
            "kind": "all",
            "children": conditions.iter().map(condition_json).collect::<Vec<_>>(),
        }),
        ConditionSpec::Any(conditions) => json!({
            "kind": "any",
            "children": conditions.iter().map(condition_json).collect::<Vec<_>>(),
        }),
        ConditionSpec::Not(inner) => json!({"kind": "not", "child": condition_json(inner)}),
    }
}
