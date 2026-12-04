use std::fs;
use std::process::Command;

fn write(path: &std::path::Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[test]
fn generate_discovers_path_dependency_metadata() {
    let workspace = tempfile::tempdir().unwrap();
    let library = workspace.path().join("fake-lib");
    let app = workspace.path().join("app");

    write(
        &library.join("Cargo.toml"),
        r#"[package]
name = "fake-lib"
version = "0.1.0"
edition = "2021"

[package.metadata.spring]
metadata = "src/generated/beans.json"
"#,
    );
    write(&library.join("src/lib.rs"), "pub mod generated;\n");
    write(
        &library.join("src/generated/beans.json"),
        r#"{
  "schema": 1,
  "generator": "cargo-spring",
  "package": "fake-lib",
  "module": "generated",
  "definitions_path": "generated::definitions",
  "beans": [{
    "name": "libBean",
    "struct_name": "LibImpl",
    "type_path": "lib::LibImpl",
    "effective_path": "lib::LibImpl",
    "role": "service",
    "primary": false,
    "public": true,
    "proxied": false,
    "traits": [{
      "name": "LibTrait",
      "path": "lib::LibTrait",
      "proxy_supported": true
    }]
  }]
}"#,
    );

    write(
        &app.join("Cargo.toml"),
        r#"[package]
name = "fake-app"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
fake-lib = { path = "../fake-lib" }
"#,
    );
    write(
        &app.join("src/consumer.rs"),
        r#"use spring::prelude::*;
#[service]
pub struct Consumer {
    #[inject]
    pub(crate) lib: Arc<dyn LibTrait>,
}
"#,
    );
    write(
        &app.join("src/main.rs"),
        "mod consumer;\nmod generated;\nfn main() {}\n",
    );

    let binary = env!("CARGO_BIN_EXE_cargo-spring");
    let output = Command::new(binary)
        .arg("generate")
        .arg("--manifest-path")
        .arg(app.join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let generated = fs::read_to_string(app.join("src/generated/mod.rs")).unwrap();
    assert!(
        generated.contains("::fake_lib::generated::definitions")
            || generated.contains(":: fake_lib :: generated :: definitions")
    );
    assert!(generated.contains("libBean"));
}
