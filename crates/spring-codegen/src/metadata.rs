use serde_json::{json, Value};

use crate::ast::{Model, Role, Scope};

/// Machine-readable bean contract exported by a library crate. Applications
/// import this file to wire cross-crate dependencies.
pub fn render(model: &Model, module_name: &str, package_name: Option<&str>) -> String {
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

            json!({
                "name": bean.name,
                "struct_name": bean.struct_name,
                "type_path": type_path,
                "effective_path": effective_path,
                "role": role,
                "scope": scope,
                "lazy": bean.lazy,
                "primary": bean.primary,
                "public": bean.public,
                "proxied": bean.proxied,
                "dependencies": bean.dependencies,
                "config_keys": bean.config_keys,
                "traits": traits,
                "accessor": format!("{module_name}::get_{}", crate::ast::snake_case(&bean.name)),
                "source": bean.source.location(),
            })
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
