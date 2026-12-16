use std::ffi::OsString;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use spring_codegen::{BeanSummary, GenerationOutcome, GeneratorOptions, ImportSpec, Severity};

#[derive(Parser)]
#[command(
    name = "cargo-spring",
    bin_name = "cargo spring",
    version,
    about = "Generate and run Rust Spring applications"
)]
struct Cli {
    #[command(subcommand)]
    command: CliCommand,
}

#[derive(Subcommand)]
enum CliCommand {
    /// Create a new Spring-style Rust application
    Init {
        name: String,
        /// Path to the `spring` framework crate; defaults to the published version
        #[arg(long)]
        framework_path: Option<PathBuf>,
    },
    /// Scan annotations and write generated bean wiring
    Generate {
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        src: Option<PathBuf>,
        #[arg(long)]
        output: Option<PathBuf>,
        /// Module name the generated file is mounted as
        #[arg(long)]
        module: Option<String>,
        /// Override the exported dependency metadata path (default beans.json next to output)
        #[arg(long)]
        metadata_output: Option<PathBuf>,
        /// Also write a markdown wiring report to this path
        #[arg(long)]
        report: Option<PathBuf>,
        /// Disable discovery of metadata from Cargo dependencies
        #[arg(long)]
        no_auto_import: bool,
        /// Import dependency metadata explicitly as ALIAS=METADATA_JSON
        #[arg(long = "import", value_name = "ALIAS=PATH")]
        imports: Vec<String>,
    },
    /// Validate the dependency graph without writing files
    Check {
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        src: Option<PathBuf>,
        /// Disable discovery of metadata from Cargo dependencies
        #[arg(long)]
        no_auto_import: bool,
        /// Import dependency metadata explicitly as ALIAS=METADATA_JSON
        #[arg(long = "import", value_name = "ALIAS=PATH")]
        imports: Vec<String>,
    },
    /// Generate, then run the application with `cargo run`
    Dev {
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        src: Option<PathBuf>,
        #[arg(long)]
        module: Option<String>,
        /// Disable discovery of metadata from Cargo dependencies
        #[arg(long)]
        no_auto_import: bool,
        /// Import dependency metadata explicitly as ALIAS=METADATA_JSON
        #[arg(long = "import", value_name = "ALIAS=PATH")]
        imports: Vec<String>,
        #[arg(last = true)]
        run_args: Vec<OsString>,
    },
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).map(|arg| arg == "spring").unwrap_or(false) {
        args.remove(1);
    }
    let cli = Cli::parse_from(args);
    match run(cli) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{} {error:#}", color("error:", "31"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        CliCommand::Init {
            name,
            framework_path,
        } => init_project(&name, framework_path.as_deref()),
        CliCommand::Generate {
            manifest_path,
            src,
            output,
            module,
            metadata_output,
            report,
            no_auto_import,
            imports,
        } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = configure_options(&root, src, module);
            if let Some(output) = output {
                options.output = output;
            }
            options.imports = discover_imports(&root, &imports, !no_auto_import)?;
            generate_project(
                &root,
                &options,
                true,
                metadata_output.as_deref(),
                report.as_deref(),
            )
        }
        CliCommand::Check {
            manifest_path,
            src,
            no_auto_import,
            imports,
        } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = configure_options(&root, src, None);
            options.imports = discover_imports(&root, &imports, !no_auto_import)?;
            generate_project(&root, &options, false, None, None)
        }
        CliCommand::Dev {
            manifest_path,
            src,
            module,
            no_auto_import,
            imports,
            run_args,
        } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = configure_options(&root, src, module);
            options.imports = discover_imports(&root, &imports, !no_auto_import)?;
            let code = generate_project(&root, &options, true, None, None)?;
            if code != ExitCode::SUCCESS {
                return Ok(code);
            }
            println!();
            println!("{} cargo run", color("running:", "36"));
            let status = ProcessCommand::new("cargo")
                .arg("run")
                .args(run_args)
                .current_dir(&root)
                .status()
                .context("failed to spawn cargo run")?;
            Ok(ExitCode::from(
                status.code().unwrap_or(1).clamp(0, 255) as u8
            ))
        }
    }
}

fn generate_project(
    root: &Path,
    options: &GeneratorOptions,
    write: bool,
    metadata_output: Option<&Path>,
    report_output: Option<&Path>,
) -> Result<ExitCode> {
    let outcome = spring_codegen::generate(options);
    print_outcome(&outcome, options);

    if outcome.has_errors() {
        return Ok(ExitCode::FAILURE);
    }

    let Some(code) = &outcome.code else {
        return Ok(ExitCode::FAILURE);
    };

    if !write {
        println!(
            "{} generated code is valid ({} bytes)",
            color("checked:", "32"),
            code.len()
        );
        return Ok(ExitCode::SUCCESS);
    }

    let output_path = absolute_path(root, &options.output);
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create output directory {}", parent.display()))?;
    }
    write_atomic(&output_path, code)?;
    format_generated(&output_path);

    let display = output_path
        .strip_prefix(root)
        .unwrap_or(&output_path)
        .display()
        .to_string();
    println!(
        "{} {display} ({} bytes)",
        color("generated:", "32"),
        code.len()
    );

    if let Some(metadata) = &outcome.metadata {
        let metadata_path = metadata_output
            .map(|path| absolute_path(root, path))
            .unwrap_or_else(|| output_path.with_file_name("beans.json"));
        if let Some(parent) = metadata_path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("cannot create metadata directory {}", parent.display())
            })?;
        }
        write_atomic(&metadata_path, metadata)?;
        let display = metadata_path
            .strip_prefix(root)
            .unwrap_or(&metadata_path)
            .display()
            .to_string();
        println!(
            "{} {display} ({} bytes)",
            color("metadata:", "32"),
            metadata.len()
        );
    }

    if let (Some(path), Some(report)) = (report_output, &outcome.report) {
        let report_path = absolute_path(root, path);
        if let Some(parent) = report_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create report directory {}", parent.display()))?;
        }
        write_atomic(&report_path, report)?;
        let display = report_path
            .strip_prefix(root)
            .unwrap_or(&report_path)
            .display()
            .to_string();
        println!(
            "{} {display} ({} bytes)",
            color("report:", "32"),
            report.len()
        );
    }

    Ok(ExitCode::SUCCESS)
}

fn absolute_path(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn print_outcome(outcome: &GenerationOutcome, options: &GeneratorOptions) {
    println!(
        "{} {} beans, {} aspects",
        color("spring codegen", "35;1"),
        outcome.beans.len(),
        outcome.aspects.len()
    );
    println!(
        "  source {}, output {}",
        options.src_dir.display(),
        options.output.display()
    );

    for diagnostic in &outcome.diagnostics {
        let rendered = diagnostic.render();
        let rendered = match diagnostic.severity {
            Severity::Error => color(&rendered, "31"),
            Severity::Warning => color(&rendered, "33"),
        };
        eprintln!("{rendered}");
    }

    if !outcome.imported.is_empty() {
        println!("\n{}", color("Imported bean metadata", "1"));
        for package in &outcome.imported {
            println!(
                "  {:<18} {} bean(s)  {}",
                package.crate_alias,
                package.bean_count,
                color(&package.metadata_path, "90")
            );
        }
    }

    if !outcome.beans.is_empty() {
        println!("\n{}", color("Beans", "1"));
        for bean in &outcome.beans {
            print_bean(bean);
        }
    }
    if !outcome.aspects.is_empty() {
        println!("\n{}", color("Aspects", "1"));
        for aspect in &outcome.aspects {
            println!(
                "  {:<24} {:<14} @{:<8} {}",
                format!("{}::{}", aspect.bean, aspect.method),
                aspect.kind,
                aspect.order,
                aspect.pointcut
            );
        }
    }

    let warnings = outcome.warnings().count();
    let errors = outcome.errors().count();
    if errors == 0 {
        let summary = if warnings == 0 {
            "validation passed".to_string()
        } else {
            format!("validation passed with {warnings} warning(s)")
        };
        println!("\n{} {summary}", color("ok:", "32"));
    } else {
        println!(
            "\n{} {errors} error(s), {warnings} warning(s)",
            color("failed:", "31")
        );
    }
}

fn print_bean(bean: &BeanSummary) {
    let role = format!("[{}]", bean.role);
    let scope = if bean.scope == "prototype" {
        color("prototype", "33")
    } else {
        bean.scope.clone()
    };
    let proxy = if bean.proxied {
        color(" AOP", "35")
    } else {
        String::new()
    };
    let dependencies = if bean.dependencies.is_empty() {
        String::new()
    } else {
        format!(" deps: {}", bean.dependencies.join(", "))
    };
    println!(
        "  {:<18} {:<16} {:<13} {:<10}{}{}",
        bean.name, bean.struct_name, role, scope, proxy, dependencies
    );
    println!("      {}", color(&bean.source, "90"));
}

fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, contents)
        .with_context(|| format!("cannot write {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

fn format_generated(path: &Path) {
    let status = ProcessCommand::new("rustfmt")
        .arg("--edition")
        .arg("2021")
        .arg("--quiet")
        .arg(path)
        .status();
    if let Ok(status) = status {
        if !status.success() {
            eprintln!(
                "{} rustfmt could not format {}",
                color("warning:", "33"),
                path.display()
            );
        }
    }
}

fn project_root(manifest_path: Option<&Path>) -> Result<PathBuf> {
    if let Some(manifest) = manifest_path {
        let manifest = if manifest.is_absolute() {
            manifest.to_path_buf()
        } else {
            std::env::current_dir()?.join(manifest)
        };
        let manifest = manifest
            .canonicalize()
            .with_context(|| format!("cannot find {}", manifest.display()))?;
        return Ok(manifest.parent().map(Path::to_path_buf).unwrap_or(manifest));
    }

    let mut current = std::env::current_dir()?.canonicalize()?;
    loop {
        if current.join("Cargo.toml").exists() {
            return Ok(current);
        }
        if !current.pop() {
            bail!("could not find Cargo.toml; run from a Rust project or pass --manifest-path");
        }
    }
}

fn init_project(name: &str, framework_path: Option<&Path>) -> Result<ExitCode> {
    if name.trim().is_empty() || name.contains('/') || name.contains('\\') {
        bail!("`{name}` is not a valid project name");
    }
    let root = std::env::current_dir()?.join(name);
    if root.join("Cargo.toml").exists() {
        bail!("{} already contains a Cargo.toml", root.display());
    }
    fs::create_dir_all(root.join("src/generated"))?;

    let spring_dependency = match framework_path {
        Some(path) => {
            let absolute = if path.is_absolute() {
                path.to_path_buf()
            } else {
                std::env::current_dir()?.join(path)
            };
            format!(
                "spring = {{ path = {:?} }}\n",
                absolute.display().to_string()
            )
        }
        None => {
            let local_facade = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .map(|crates| crates.join("spring"))
                .filter(|path| path.join("Cargo.toml").exists());
            match local_facade {
                Some(path) => format!("spring = {{ path = {:?} }}\n", path.display().to_string()),
                None => "spring = \"0.1\"\n".to_string(),
            }
        }
    };

    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\n{spring_dependency}serde = {{ version = \"1\", features = [\"derive\"] }}\n"
        ),
    )?;

    fs::write(
        root.join("src/beans.rs"),
        r#"use spring::prelude::*;

#[service]
pub struct GreetingService {
    #[value("greeting.message", default = "Hello from Rust Spring")]
    pub(crate) message: String,
}

impl GreetingService {
    pub fn greet(&self) -> String {
        self.message.clone()
    }
}
"#,
    )?;

    fs::write(
        root.join("src/main.rs"),
        r#"mod beans;
mod generated;

use spring::prelude::*;

fn main() -> SpringResult<()> {
    SpringApplication::builder()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run(|ctx| {
            let service = generated::get_greeting_service(ctx)?;
            println!("{}", service.greet());
            Ok(())
        })
}
"#,
    )?;

    fs::write(
        root.join("src/generated/mod.rs"),
        "// Run `cargo spring generate` to produce bean wiring.\n",
    )?;

    fs::write(
        root.join("application.toml"),
        r#"[spring.application]
name = "spring-app"

[spring.dashboard]
enabled = true
port = 8090

[greeting]
message = "Hello from Rust Spring"
"#,
    )?;
    fs::write(root.join(".gitignore"), "/target\n")?;

    let options = configure_options(&root, None, None);
    let code = generate_project(&root, &options, true, None, None)?;
    println!("\nCreated {} at {}", color(name, "32;1"), root.display());
    println!("Next: cd {name} && cargo spring dev");
    Ok(code)
}

fn configure_options(
    root: &Path,
    src: Option<PathBuf>,
    module: Option<String>,
) -> GeneratorOptions {
    let mut options = GeneratorOptions::new(root);
    if let Some(src) = src {
        options.src_dir = src;
    }
    if let Some(module) = module {
        options.module_name = module;
    }
    options.package_name = package_name(root);
    options
}

fn package_name(root: &Path) -> Option<String> {
    let source = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let manifest: toml::Value = toml::from_str(&source).ok()?;
    manifest
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(|name| name.as_str())
        .map(ToString::to_string)
}

fn color(text: &str, code: &str) -> String {
    if std::io::stdout().is_terminal() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn discover_imports(root: &Path, explicit: &[String], auto: bool) -> Result<Vec<ImportSpec>> {
    let mut imports = Vec::new();
    let mut aliases = std::collections::HashSet::new();
    for raw in explicit {
        let (alias, path) = raw.split_once('=').ok_or_else(|| {
            anyhow::anyhow!(
                "invalid --import `{raw}`; expected ALIAS=METADATA_JSON, e.g. --import my_lib=../lib/src/generated/beans.json"
            )
        })?;
        if alias.trim().is_empty() || path.trim().is_empty() {
            bail!("invalid --import `{raw}`; alias and path must not be empty");
        }
        if !aliases.insert(alias.to_string()) {
            bail!("duplicate --import for alias `{alias}`");
        }
        imports.push(ImportSpec {
            crate_alias: alias.to_string(),
            metadata_path: absolute_path(root, Path::new(path)),
        });
    }

    if !auto {
        return Ok(imports);
    }

    match auto_discover_imports(root) {
        Ok(discovered) => {
            for import in discovered {
                if aliases.insert(import.crate_alias.clone()) {
                    imports.push(import);
                }
            }
        }
        Err(error) => {
            eprintln!(
                "{} could not discover dependency metadata: {error:#}",
                color("warning:", "33")
            );
        }
    }
    imports.sort_by(|left, right| left.crate_alias.cmp(&right.crate_alias));
    Ok(imports)
}

fn auto_discover_imports(root: &Path) -> Result<Vec<ImportSpec>> {
    // `--no-deps` avoids downloading or resolving the whole dependency graph
    // just to discover metadata. Path/workspace dependencies are described
    // directly; registry dependencies are looked up in CARGO_HOME.
    let output = ProcessCommand::new("cargo")
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--no-deps")
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .current_dir(root)
        .output()
        .context("failed to run cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("cargo metadata returned invalid JSON")?;
    let packages = metadata
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let root_manifest = root
        .join("Cargo.toml")
        .canonicalize()
        .unwrap_or_else(|_| root.join("Cargo.toml"));
    let Some(root_package) = packages.iter().find(|package| {
        package
            .get("manifest_path")
            .and_then(serde_json::Value::as_str)
            .map(Path::new)
            .map(|path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
            .as_deref()
            == Some(root_manifest.as_path())
    }) else {
        return Ok(Vec::new());
    };

    let mut imports = Vec::new();
    let mut seen_dirs = std::collections::HashSet::new();
    let Some(dependencies) = root_package
        .get("dependencies")
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(imports);
    };
    for dependency in dependencies {
        if dependency
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .map(|kind| kind != "normal")
            .unwrap_or(false)
        {
            continue;
        }
        if dependency
            .get("optional")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        if dependency
            .get("target")
            .map(|target| !target.is_null())
            .unwrap_or(false)
        {
            continue;
        }
        let Some(package_name) = dependency.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let alias = dependency
            .get("rename")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(package_name)
            .replace('-', "_");
        if !is_valid_crate_alias(&alias) {
            eprintln!(
                "{} dependency alias `{alias}` is not a usable Rust identifier; use --import",
                color("warning:", "33")
            );
            continue;
        }

        let package_dir =
            if let Some(path) = dependency.get("path").and_then(serde_json::Value::as_str) {
                let path = PathBuf::from(path);
                if path.is_absolute() {
                    path
                } else {
                    root.join(path)
                }
            } else {
                match registry_package_dir(package_name) {
                    Some(path) => path,
                    None => continue,
                }
            };
        if !seen_dirs.insert(package_dir.clone()) {
            continue;
        }
        let Some(metadata_path) = spring_metadata_path(&package_dir, package_name) else {
            continue;
        };
        imports.push(ImportSpec {
            crate_alias: alias,
            metadata_path,
        });
    }
    imports.sort_by(|left, right| left.crate_alias.cmp(&right.crate_alias));
    Ok(imports)
}

fn spring_metadata_path(package_dir: &Path, expected_name: &str) -> Option<PathBuf> {
    let manifest_path = package_dir.join("Cargo.toml");
    let source = fs::read_to_string(&manifest_path).ok()?;
    let manifest: toml::Value = toml::from_str(&source).ok()?;
    if manifest
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(|name| name.as_str())
        != Some(expected_name)
    {
        return None;
    }
    let marker = manifest
        .get("package")
        .and_then(|package| package.get("metadata"))
        .and_then(|metadata| metadata.get("spring"))
        .and_then(|spring| spring.get("metadata"))
        .and_then(|metadata| metadata.as_str());
    let relative = marker.unwrap_or("src/generated/beans.json");
    let metadata_path = package_dir.join(relative);
    if metadata_path.exists() {
        Some(metadata_path)
    } else {
        if marker.is_some() {
            eprintln!(
                "{} dependency `{expected_name}` declares spring metadata at {}, but the file does not exist; run `cargo spring generate` in that crate",
                color("warning:", "33"),
                metadata_path.display()
            );
        }
        None
    }
}

fn registry_package_dir(name: &str) -> Option<PathBuf> {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))?;
    let registry_src = cargo_home.join("registry/src");
    let mut candidates = Vec::new();
    for registry in fs::read_dir(registry_src).ok()?.flatten() {
        let registry = registry.path();
        if !registry.is_dir() {
            continue;
        }
        for entry in fs::read_dir(registry).ok()?.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let directory = entry.file_name().to_string_lossy().to_string();
            if directory
                .strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('-'))
                .map(|version| version.chars().next().is_some_and(|ch| ch.is_ascii_digit()))
                .unwrap_or(false)
            {
                candidates.push(path);
            }
        }
    }
    candidates.sort();
    let matching: Vec<PathBuf> = candidates
        .into_iter()
        .filter(|path| spring_metadata_path(path, name).is_some())
        .collect();
    match matching.as_slice() {
        [path] => Some(path.clone()),
        [] => None,
        _ => {
            eprintln!(
                "{} multiple registry sources for `{name}` contain spring metadata; use --import to choose one",
                color("warning:", "33")
            );
            None
        }
    }
}

fn is_valid_crate_alias(value: &str) -> bool {
    syn::parse_str::<syn::Ident>(value)
        .map(|ident| ident == value)
        .unwrap_or(false)
}
