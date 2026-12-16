use serde_json::{json, Map, Value};

use crate::ast::{Model, Role, Scope};
use crate::resolve::WiringDecision;

/// Machine-readable bean contract exported by a library crate. Applications
/// import this file to wire cross-crate dependencies.
pub fn render(
    model: &Model,
    module_name: &str,
    package_name: Option<&str>,
    decisions: &[WiringDecision],
) -> String {
    let beans: Vec<Value> = model
        .beans
        .iter()
        .map(|bean| {
            let traits: Vec<Value> = bean
                .traits
                .iter()
                .filter_map(|trait_use| {
                    let trait_model = model.traits.get(&trait_use.name)?;
                    if !trait_model.public {
                        return None;
                    }
                    Some(json!({
                        "name": trait_use.name,
                        "path": crate_relative_path(&trait_model.path),
                        "proxy_supported": trait_use.proxy_supported,
                    }))
                })
                .collect();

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
            if !wiring.is_empty() {
                entry.insert("wiring".into(), json!(wiring));
            }
            Value::Object(entry)
        })
        .collect();

    let document = json!({
        "schema": 1,
        "generator": "cargo-spring",
        "package": package_name.unwrap_or_default(),
        "module": module_name,
        "definitions_path": format!("{module_name}::definitions"),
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
