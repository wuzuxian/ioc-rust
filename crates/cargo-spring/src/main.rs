use std::ffi::OsString;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use spring_codegen::{BeanSummary, GenerationOutcome, GeneratorOptions, Severity};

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
    },
    /// Validate the dependency graph without writing files
    Check {
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        src: Option<PathBuf>,
    },
    /// Generate, then run the application with `cargo run`
    Dev {
        #[arg(long)]
        manifest_path: Option<PathBuf>,
        #[arg(long)]
        src: Option<PathBuf>,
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
        } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = GeneratorOptions::new(&root);
            if let Some(src) = src {
                options.src_dir = src;
            }
            if let Some(output) = output {
                options.output = output;
            }
            generate_project(&root, &options, true)
        }
        CliCommand::Check { manifest_path, src } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = GeneratorOptions::new(&root);
            if let Some(src) = src {
                options.src_dir = src;
            }
            generate_project(&root, &options, false)
        }
        CliCommand::Dev {
            manifest_path,
            src,
            run_args,
        } => {
            let root = project_root(manifest_path.as_deref())?;
            let mut options = GeneratorOptions::new(&root);
            if let Some(src) = src {
                options.src_dir = src;
            }
            let code = generate_project(&root, &options, true)?;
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

fn generate_project(root: &Path, options: &GeneratorOptions, write: bool) -> Result<ExitCode> {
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

    let output_path = if options.output.is_absolute() {
        options.output.clone()
    } else {
        root.join(&options.output)
    };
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
    Ok(ExitCode::SUCCESS)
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

    let options = GeneratorOptions::new(&root);
    let code = generate_project(&root, &options, true)?;
    println!("\nCreated {} at {}", color(name, "32;1"), root.display());
    println!("Next: cd {name} && cargo spring dev");
    Ok(code)
}

fn color(text: &str, code: &str) -> String {
    if std::io::stdout().is_terminal() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}
