use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use syn::Path as SynPath;

use crate::diagnostic::Diagnostic;

/// An opt-in dependency metadata contract. The CLI discovers these from direct
/// Cargo dependencies; tests and custom build setups can provide them directly.
#[derive(Clone, Debug)]
pub struct ImportSpec {
    pub crate_alias: String,
    pub metadata_path: PathBuf,
}

#[derive(Default)]
pub struct ImportedPackages {
    pub packages: Vec<ImportedPackage>,
}

pub struct ImportedPackage {
    pub crate_alias: String,
    pub metadata_path: String,
    pub definitions_path: SynPath,
    pub beans: Vec<ImportedBean>,
}

#[derive(Clone)]
pub struct ImportedBean {
    pub name: String,
    pub struct_name: String,
    pub type_path: SynPath,
    pub effective_path: SynPath,
    pub primary: bool,
    pub public: bool,
    pub proxied: bool,
    pub traits: Vec<ImportedTrait>,
}

#[derive(Clone)]
pub struct ImportedTrait {
    pub name: String,
    pub path: SynPath,
    pub proxy_supported: bool,
}

pub fn load(
    project_root: &Path,
    specs: &[ImportSpec],
    diagnostics: &mut Vec<Diagnostic>,
) -> ImportedPackages {
    let mut imported = ImportedPackages::default();
    let mut aliases = std::collections::HashSet::new();
    let mut bean_origins: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for spec in specs {
        if !is_valid_ident(&spec.crate_alias) {
            diagnostics.push(Diagnostic::error(
                "E0300",
                format!(
                    "imported crate alias `{}` is not a valid Rust identifier",
                    spec.crate_alias
                ),
            ));
            continue;
        }
        if !aliases.insert(spec.crate_alias.clone()) {
            diagnostics.push(Diagnostic::error(
                "E0301",
                format!("duplicate import for crate alias `{}`", spec.crate_alias),
            ));
            continue;
        }

        let metadata_path = if spec.metadata_path.is_absolute() {
            spec.metadata_path.clone()
        } else {
            project_root.join(&spec.metadata_path)
        };
        let source = match fs::read_to_string(&metadata_path) {
            Ok(source) => source,
            Err(error) => {
                diagnostics.push(Diagnostic::error(
                    "E0302",
                    format!(
                        "cannot read metadata for `{}` at {}: {error}",
                        spec.crate_alias,
                        metadata_path.display()
                    ),
                ));
                continue;
            }
        };
        let document: Value = match serde_json::from_str(&source) {
            Ok(document) => document,
            Err(error) => {
                diagnostics.push(Diagnostic::error(
                    "E0303",
                    format!(
                        "invalid metadata JSON for `{}` at {}: {error}",
                        spec.crate_alias,
                        metadata_path.display()
                    ),
                ));
                continue;
            }
        };

        if document.get("schema").and_then(Value::as_u64) != Some(1) {
            diagnostics.push(Diagnostic::error(
                "E0304",
                format!(
                    "unsupported spring metadata schema in {}; expected schema 1",
                    metadata_path.display()
                ),
            ));
            continue;
        }
        if document
            .get("generator")
            .and_then(Value::as_str)
            .map(|generator| generator != "cargo-spring")
            .unwrap_or(true)
        {
            diagnostics.push(Diagnostic::error(
                "E0305",
                format!(
                    "{} is not a cargo-spring bean metadata file",
                    metadata_path.display()
                ),
            ));
            continue;
        }

        let definitions_path = match document
            .get("definitions_path")
            .and_then(Value::as_str)
            .and_then(|path| qualified_path(&spec.crate_alias, path))
        {
            Some(path) => path,
            None => {
                diagnostics.push(Diagnostic::error(
                    "E0306",
                    format!(
                        "{} does not contain a valid definitions_path",
                        metadata_path.display()
                    ),
                ));
                continue;
            }
        };

        let mut package = ImportedPackage {
            crate_alias: spec.crate_alias.clone(),
            metadata_path: metadata_path.display().to_string(),
            definitions_path,
            beans: Vec::new(),
        };
        let Some(beans) = document.get("beans").and_then(Value::as_array) else {
            diagnostics.push(Diagnostic::error(
                "E0307",
                format!("{} does not contain a beans array", metadata_path.display()),
            ));
            continue;
        };

        for bean in beans {
            match imported_bean(&spec.crate_alias, bean) {
                Ok(bean) => {
                    if package
                        .beans
                        .iter()
                        .any(|existing| existing.name == bean.name)
                    {
                        diagnostics.push(Diagnostic::error(
                            "E0308",
                            format!(
                                "duplicate bean `{}` in metadata for `{}`",
                                bean.name, spec.crate_alias
                            ),
                        ));
                        continue;
                    }
                    if let Some(previous) =
                        bean_origins.insert(bean.name.clone(), spec.crate_alias.clone())
                    {
                        diagnostics.push(Diagnostic::error(
                            "E0309",
                            format!(
                                "bean name `{}` is exported by both `{previous}` and `{}`; rename one",
                                bean.name, spec.crate_alias
                            ),
                        ));
                    }
                    package.beans.push(bean);
                }
                Err(message) => diagnostics.push(Diagnostic::error(
                    "E0310",
                    format!(
                        "invalid bean metadata in `{}` ({}): {message}",
                        spec.crate_alias,
                        metadata_path.display()
                    ),
                )),
            }
        }
        imported.packages.push(package);
    }

    imported
}

fn imported_bean(alias: &str, value: &Value) -> Result<ImportedBean, String> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "missing bean name".to_string())?
        .to_string();
    let struct_name = value
        .get("struct_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing struct_name".to_string())?
        .to_string();
    let type_path = value
        .get("type_path")
        .and_then(Value::as_str)
        .and_then(|path| qualified_path(alias, path))
        .ok_or_else(|| "missing or invalid type_path".to_string())?;
    let effective_path = value
        .get("effective_path")
        .and_then(Value::as_str)
        .and_then(|path| qualified_path(alias, path))
        .ok_or_else(|| "missing or invalid effective_path".to_string())?;
    let traits = match value.get("traits").and_then(Value::as_array) {
        Some(traits) => traits
            .iter()
            .filter_map(|trait_value| {
                let name = trait_value.get("name")?.as_str()?.to_string();
                let path = qualified_path(alias, trait_value.get("path")?.as_str()?)?;
                Some(ImportedTrait {
                    name,
                    path,
                    proxy_supported: trait_value
                        .get("proxy_supported")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
            })
            .collect(),
        None => Vec::new(),
    };

    Ok(ImportedBean {
        name,
        struct_name,
        type_path,
        effective_path,
        primary: value
            .get("primary")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        public: value
            .get("public")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        proxied: value
            .get("proxied")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        traits,
    })
}

fn qualified_path(alias: &str, relative: &str) -> Option<SynPath> {
    let relative = relative.trim();
    if relative.is_empty()
        || relative.starts_with("::")
        || relative.starts_with("crate::")
        || relative.contains(' ')
    {
        return None;
    }
    syn::parse_str(&format!("::{alias}::{relative}")).ok()
}

fn is_valid_ident(value: &str) -> bool {
    syn::parse_str::<syn::Ident>(value)
        .map(|ident| ident == value)
        .unwrap_or(false)
}
