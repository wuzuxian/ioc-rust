use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use syn::{Path as SynPath, PathArguments};

use crate::ast::ConditionSpec;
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
    pub role: String,
    pub scope: String,
    pub lazy: bool,
    pub primary: bool,
    pub public: bool,
    pub dependencies: Vec<String>,
    pub config_keys: Vec<String>,
    pub source_file: Option<String>,
    pub source_line: Option<u32>,
    pub condition: Option<ConditionSpec>,
    /// `::alias::generated::__spring_definition_N` for per-bean assembly.
    pub definition_builder: Option<SynPath>,
    /// `::alias::generated::__spring_typed_factory_N` (schema 2, public
    /// proxyable beans); the app-side wrap proxy constructs the original
    /// through it.
    pub typed_factory: Option<SynPath>,
    /// `::alias::generated::__spring_typed_destroy_N` (schema 2, beans with
    /// `#[pre_destroy]`); replacement definitions forward destruction to it.
    pub destroy_fn: Option<SynPath>,
    pub traits: Vec<ImportedTrait>,
    /// Trait method signatures are present (schema 2). Schema 1 libraries
    /// cannot take part in cross-crate AOP (E0312 when advised).
    pub has_signatures: bool,
    /// Trait name -> advised method names (app advices matched these).
    pub advised_methods: BTreeMap<String, BTreeSet<String>>,
    /// Indices into `ResolvedModel::advices`, mirroring local `Bean`.
    pub proxy_advices: Vec<usize>,
}

impl ImportedBean {
    /// True when the app wrap-proxies this bean.
    pub fn advised(&self) -> bool {
        !self.proxy_advices.is_empty()
    }

    /// The trait the wrap proxy forwards through (first proxyable trait),
    /// mirroring the injection surface the library exported.
    pub fn primary_trait(&self) -> Option<&ImportedTrait> {
        self.traits
            .iter()
            .find(|trait_use| trait_use.proxy_supported)
    }
}

#[derive(Clone)]
pub struct ImportedTrait {
    pub name: String,
    pub path: SynPath,
    pub proxy_supported: bool,
    /// Method signatures (schema 2, `proxy_supported` traits only). Types are
    /// already qualified for the importing crate.
    pub methods: Vec<ImportedTraitMethod>,
}

#[derive(Clone)]
pub struct ImportedTraitMethod {
    pub name: String,
    pub params: Vec<syn::Type>,
    /// Full return type (`None` for unit returns); signatures for
    /// pass-through methods are rebuilt from it.
    pub output: Option<syn::Type>,
    /// `SpringResult<T>` payload used for pairing validations; `None` also
    /// covers non-`SpringResult` returns, distinguished by `spring_result`.
    pub result: Option<syn::Type>,
    pub spring_result: bool,
    pub is_async: bool,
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

        let schema = document.get("schema").and_then(Value::as_u64);
        if !matches!(schema, Some(1 | 2)) {
            diagnostics.push(Diagnostic::error(
                "E0304",
                format!(
                    "unsupported spring metadata schema in {}; expected schema 1 or 2",
                    metadata_path.display()
                ),
            ));
            continue;
        }
        let has_signatures = schema == Some(2);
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

        // Per-bean definition builders, index-aligned with the beans array.
        let definition_builders: Vec<Option<SynPath>> = document
            .get("definition_builders")
            .and_then(Value::as_array)
            .map(|builders| {
                builders
                    .iter()
                    .map(|builder| {
                        builder
                            .as_str()
                            .and_then(|path| qualified_path(&spec.crate_alias, path))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if has_signatures && definition_builders.len() != beans.len() {
            diagnostics.push(Diagnostic::error(
                "E0310",
                format!(
                    "definition_builders length ({}) does not match beans length ({}) in `{}` ({})",
                    definition_builders.len(),
                    beans.len(),
                    spec.crate_alias,
                    metadata_path.display()
                ),
            ));
            continue;
        }

        for (index, bean) in beans.iter().enumerate() {
            match imported_bean(
                &spec.crate_alias,
                bean,
                has_signatures,
                definition_builders.get(index).cloned().flatten(),
            ) {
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

fn imported_bean(
    alias: &str,
    value: &Value,
    has_signatures: bool,
    definition_builder: Option<SynPath>,
) -> Result<ImportedBean, String> {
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
            .map(|trait_value| imported_trait(alias, trait_value, has_signatures))
            .collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    let (source_file, source_line) = parse_source(value.get("source").and_then(Value::as_str));

    // Schema 2 promises per-bean builders (length-checked by the caller);
    // a bean without one cannot join per-bean assembly, so reject it here.
    if has_signatures && definition_builder.is_none() {
        return Err("missing definition_builder entry".to_string());
    }

    Ok(ImportedBean {
        definition_builder,
        typed_factory: optional_path(alias, value, "typed_factory")?,
        destroy_fn: optional_path(alias, value, "destroy_fn")?,
        condition: match value.get("condition") {
            Some(condition) => Some(
                parse_condition(condition)
                    .ok_or_else(|| "invalid condition descriptor".to_string())?,
            ),
            None => None,
        },
        name,
        struct_name,
        type_path,
        effective_path,
        role: value
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("component")
            .to_string(),
        scope: value
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("singleton")
            .to_string(),
        lazy: value.get("lazy").and_then(Value::as_bool).unwrap_or(false),
        primary: value
            .get("primary")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        public: value
            .get("public")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dependencies: string_list(value.get("dependencies")),
        config_keys: string_list(value.get("config_keys")),
        source_file,
        source_line,
        traits,
        has_signatures,
        advised_methods: BTreeMap::new(),
        proxy_advices: Vec::new(),
    })
}

fn imported_trait(
    alias: &str,
    value: &Value,
    has_signatures: bool,
) -> Result<ImportedTrait, String> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing trait name".to_string())?
        .to_string();
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .and_then(|path| qualified_path(alias, path))
        .ok_or_else(|| "missing or invalid trait path".to_string())?;
    let proxy_supported = value
        .get("proxy_supported")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let methods = match value.get("methods").and_then(Value::as_array) {
        Some(methods) if has_signatures => methods
            .iter()
            .map(|method| imported_trait_method(alias, method))
            .collect::<Result<Vec<_>, _>>()?,
        _ => Vec::new(),
    };
    Ok(ImportedTrait {
        name,
        path,
        proxy_supported,
        methods,
    })
}

fn imported_trait_method(alias: &str, value: &Value) -> Result<ImportedTraitMethod, String> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing method name".to_string())?
        .to_string();
    let params = value
        .get("params")
        .and_then(Value::as_array)
        .map(|params| {
            params
                .iter()
                .map(|param| qualified_type(alias, param.as_str().unwrap_or_default()))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let spring_result = value
        .get("spring_result")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let parse_type_field = |field: &str| -> Result<Option<syn::Type>, String> {
        match value.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(type_string)) => {
                Some(qualified_type(alias, type_string)).transpose()
            }
            Some(_) => Err(format!("invalid {field} type")),
        }
    };
    let output = parse_type_field("result")?;
    let result = parse_type_field("result_inner")?;
    Ok(ImportedTraitMethod {
        name,
        params,
        output,
        result,
        spring_result,
        is_async: value
            .get("is_async")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Qualifies a signature type string for the importing crate: crate-relative
/// paths get the library alias prefix, absolute paths (`::…`, extern crates)
/// stay as the library resolved them.
fn qualified_type(alias: &str, type_string: &str) -> Result<syn::Type, String> {
    let ty: syn::Type =
        syn::parse_str(type_string).map_err(|_| format!("invalid type `{type_string}`"))?;
    let mut qualified = ty;
    qualify_type(&mut qualified, alias);
    Ok(qualified)
}

fn qualify_type(ty: &mut syn::Type, alias: &str) {
    match ty {
        syn::Type::Path(type_path) if type_path.qself.is_none() => {
            let needs_alias =
                type_path.path.leading_colon.is_none() && type_path.path.segments.len() > 1;
            if needs_alias {
                let relative = type_path.path.segments.clone();
                if let Ok(path) = syn::parse_str::<SynPath>(&format!("::{alias}")) {
                    let mut segments = path.segments;
                    segments.extend(relative);
                    type_path.path.segments = segments;
                }
            } else {
                for segment in type_path.path.segments.iter_mut() {
                    if let PathArguments::AngleBracketed(arguments) = &mut segment.arguments {
                        for argument in arguments.args.iter_mut() {
                            if let syn::GenericArgument::Type(inner) = argument {
                                qualify_type(inner, alias);
                            }
                        }
                    }
                }
            }
        }
        syn::Type::Reference(reference) => qualify_type(&mut reference.elem, alias),
        _ => {}
    }
}

fn optional_path(alias: &str, value: &Value, field: &str) -> Result<Option<SynPath>, String> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path)) => qualified_path(alias, path)
            .map(Some)
            .ok_or_else(|| format!("invalid {field}")),
        Some(_) => Err(format!("invalid {field}")),
    }
}

fn parse_source(source: Option<&str>) -> (Option<String>, Option<u32>) {
    let Some(source) = source else {
        return (None, None);
    };
    // `file:line:column`; the file part may contain colons on some hosts,
    // so split from the right.
    let mut parts: Vec<&str> = source.rsplitn(3, ':').collect();
    parts.reverse();
    let line = parts.get(1).and_then(|line| line.parse().ok());
    let file = parts.first().map(|file| (*file).to_string());
    (file, line)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Rebuilds the codegen-side condition AST from the schema 2 descriptor.
fn parse_condition(value: &Value) -> Option<ConditionSpec> {
    match value.get("kind")?.as_str()? {
        "property" => Some(ConditionSpec::Property {
            key: value.get("key")?.as_str()?.to_string(),
            value: value
                .get("value")
                .and_then(Value::as_str)
                .map(str::to_string),
        }),
        "bean" => Some(ConditionSpec::Bean {
            target: value.get("target")?.as_str()?.to_string(),
        }),
        "missing_bean" => Some(ConditionSpec::MissingBean {
            target: value.get("target")?.as_str()?.to_string(),
        }),
        "single_bean" => Some(ConditionSpec::SingleBean {
            target: value.get("target")?.as_str()?.to_string(),
        }),
        "profile" => Some(ConditionSpec::Profile {
            profiles: value
                .get("profiles")?
                .as_array()?
                .iter()
                .map(|profile| profile.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?,
        }),
        "all" => Some(ConditionSpec::All(parse_children(value)?)),
        "any" => Some(ConditionSpec::Any(parse_children(value)?)),
        "not" => Some(ConditionSpec::Not(Box::new(parse_condition(
            value.get("child")?,
        )?))),
        _ => None,
    }
}

fn parse_children(value: &Value) -> Option<Vec<ConditionSpec>> {
    value
        .get("children")?
        .as_array()?
        .iter()
        .map(parse_condition)
        .collect()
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
