//! Annotation scanner and Rust code generator for the Rust Spring framework.
//!
//! The generator reads annotated source, validates the dependency graph and
//! emits explicit Rust wiring. Nothing here is used at application runtime.

mod ast;
mod diagnostic;
mod emit;
mod imports;
mod metadata;
mod pointcut;
mod report;
mod resolve;

use std::path::PathBuf;

pub use diagnostic::{Diagnostic, Severity};
pub use imports::ImportSpec;

#[derive(Clone, Debug)]
pub struct GeneratorOptions {
    pub project_root: PathBuf,
    pub src_dir: PathBuf,
    pub output: PathBuf,
    /// Name of the module the generated file is mounted as (default `generated`).
    pub module_name: String,
    /// Optional package name included in exported metadata.
    pub package_name: Option<String>,
    /// Bean metadata exported by dependency crates.
    pub imports: Vec<ImportSpec>,
}

impl GeneratorOptions {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            src_dir: PathBuf::from("src"),
            output: PathBuf::from("src/generated/mod.rs"),
            module_name: "generated".to_string(),
            package_name: None,
            imports: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BeanSummary {
    pub name: String,
    pub struct_name: String,
    pub role: String,
    pub scope: String,
    pub dependencies: Vec<String>,
    /// Targets resolved through `spring::Lazy<T>` slots after refresh.
    pub lazy_dependencies: Vec<String>,
    pub proxied: bool,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct AspectSummary {
    pub bean: String,
    pub method: String,
    pub kind: String,
    pub pointcut: String,
    pub order: i32,
}

#[derive(Clone, Debug)]
pub struct ImportSummary {
    pub crate_alias: String,
    pub bean_count: usize,
    pub metadata_path: String,
}

pub struct GenerationOutcome {
    pub code: Option<String>,
    /// JSON contract consumed by dependent applications. Present when
    /// generation succeeds, even if this crate is an application.
    pub metadata: Option<String>,
    pub beans: Vec<BeanSummary>,
    pub aspects: Vec<AspectSummary>,
    pub imported: Vec<ImportSummary>,
    /// Markdown wiring report, present when generation succeeds.
    pub report: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl GenerationOutcome {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
    }

    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
    }

    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Warning)
    }
}

pub fn generate(options: &GeneratorOptions) -> GenerationOutcome {
    let project_root = options
        .project_root
        .canonicalize()
        .unwrap_or_else(|_| options.project_root.clone());
    let src_dir = if options.src_dir.is_absolute() {
        options.src_dir.clone()
    } else {
        project_root.join(&options.src_dir)
    };
    let output = if options.output.is_absolute() {
        options.output.clone()
    } else {
        project_root.join(&options.output)
    };

    let mut import_diagnostics = Vec::new();
    let imported = imports::load(&project_root, &options.imports, &mut import_diagnostics);

    let mut model = ast::scan(&project_root, &src_dir, &output);
    model.diagnostics.extend(import_diagnostics);
    let mut resolved = resolve::resolve(model, imported);
    if resolved.model.beans.is_empty() {
        resolved.model.diagnostics.push(Diagnostic::warning(
            "W0000",
            "no annotated beans found; generated module is empty",
        ));
    }

    let beans: Vec<BeanSummary> = resolved
        .model
        .beans
        .iter()
        .map(|bean| BeanSummary {
            name: bean.name.clone(),
            struct_name: bean.struct_name.clone(),
            role: bean.role.as_str().to_string(),
            scope: match bean.scope {
                ast::Scope::Singleton => "singleton",
                ast::Scope::Prototype => "prototype",
            }
            .to_string(),
            dependencies: bean.dependencies.clone(),
            lazy_dependencies: bean.lazy_dependencies.clone(),
            proxied: bean.proxied,
            source: bean.source.location(),
        })
        .collect();

    let aspects: Vec<AspectSummary> = resolved
        .advices
        .iter()
        .map(|advice| AspectSummary {
            bean: advice.aspect_bean.clone(),
            method: advice.method.clone(),
            kind: advice.kind.as_str().to_string(),
            pointcut: advice.pointcut.clone(),
            order: advice.order,
        })
        .collect();

    let imported: Vec<ImportSummary> = resolved
        .imports
        .packages
        .iter()
        .map(|package| ImportSummary {
            crate_alias: package.crate_alias.clone(),
            bean_count: package.beans.len(),
            metadata_path: package.metadata_path.clone(),
        })
        .collect();

    let diagnostics = resolved.model.diagnostics.clone();
    let success = !diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error);
    let code = if success {
        Some(emit::render(&resolved))
    } else {
        None
    };
    let report = if success {
        Some(report::render(&resolved))
    } else {
        None
    };
    let metadata = if success {
        Some(metadata::render(
            &resolved.model,
            &options.module_name,
            options.package_name.as_deref(),
            &resolved.decisions,
        ))
    } else {
        None
    };

    GenerationOutcome {
        code,
        metadata,
        beans,
        aspects,
        imported,
        report,
        diagnostics,
    }
}
