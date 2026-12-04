//! Annotation scanner and Rust code generator for the Rust Spring framework.
//!
//! The generator reads annotated source, validates the dependency graph and
//! emits explicit Rust wiring. Nothing here is used at application runtime.

mod ast;
mod diagnostic;
mod emit;
mod pointcut;
mod resolve;

use std::path::PathBuf;

pub use diagnostic::{Diagnostic, Severity};

#[derive(Clone, Debug)]
pub struct GeneratorOptions {
    pub project_root: PathBuf,
    pub src_dir: PathBuf,
    pub output: PathBuf,
}

impl GeneratorOptions {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            src_dir: PathBuf::from("src"),
            output: PathBuf::from("src/generated/mod.rs"),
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

pub struct GenerationOutcome {
    pub code: Option<String>,
    pub beans: Vec<BeanSummary>,
    pub aspects: Vec<AspectSummary>,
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

    let model = ast::scan(&project_root, &src_dir, &output);
    let mut resolved = resolve::resolve(model);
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

    let diagnostics = resolved.model.diagnostics.clone();
    let code = if diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        None
    } else {
        Some(emit::render(&resolved))
    };

    GenerationOutcome {
        code,
        beans,
        aspects,
        diagnostics,
    }
}
