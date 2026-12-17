//! Compile-level proxy integration tests: run `cargo spring generate` on a
//! fixed fixture crate and then `cargo check` the result. Codegen tests only
//! assert token text; this catches "the generated proxies no longer compile"
//! regressions (sync proxy, async proxy with an external type in the
//! signature, `#[bean]`, `Lazy<T>`, collection injection) without running the
//! examples by hand. Requires the usual CLI test preconditions: a local
//! toolchain and the workspace's dependency cache.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("cargo-spring lives at <root>/crates/cargo-spring")
        .to_path_buf()
}

/// Writes a standalone fixture crate that depends on the workspace's `spring`
/// facade through a path dependency. The workspace lockfile is copied so the
/// fixture resolves the exact dependency versions already in the local cargo
/// cache, letting `cargo check --offline` reuse the shared target directory.
fn write_fixture(directory: &Path, beans_source: &str) {
    let spring_path = workspace_root().join("crates").join("spring");
    write(
        &directory.join("Cargo.toml"),
        &format!(
            r#"[package]
name = "proxy-fixture"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
spring = {{ path = {:?} }}
"#,
            spring_path.display().to_string()
        ),
    );
    let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).unwrap();
    write(&directory.join("Cargo.lock"), &lock);
    write(
        &directory.join("src/main.rs"),
        "mod beans;\nmod generated;\n\nfn main() {}\n",
    );
    write(&directory.join("src/beans.rs"), beans_source);
}

fn run_cli(arguments: &[&std::ffi::OsStr]) -> (bool, String, String) {
    let binary = env!("CARGO_BIN_EXE_cargo-spring");
    let output = Command::new(binary).args(arguments).output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// One fixture exercising every generated-code surface the codegen tests
/// assert textually: sync around proxy, async around proxy whose signature
/// carries an external type (`std::time::Duration`), `#[bean]` factory,
/// `Lazy<T>` injection and ordered collection injection.
const PROXY_FIXTURE: &str = r#"
use std::time::Duration;
use spring::prelude::*;

pub trait Greeting: Send + Sync {
    fn greet(&self, name: String) -> SpringResult<String>;
}

#[service]
pub struct LoudGreeting;

impl Greeting for LoudGreeting {
    fn greet(&self, name: String) -> SpringResult<String> {
        Ok(format!("HELLO, {name}!"))
    }
}

#[aspect(order = 1)]
pub struct GreetingAspect;

impl GreetingAspect {
    #[around("Greeting.greet")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}

#[spring::async_trait]
pub trait AsyncRepo: Send + Sync {
    async fn load(&self, id: u64, delay: Duration) -> SpringResult<String>;
}

#[service]
pub struct MemoryRepo;

#[spring::async_trait]
impl AsyncRepo for MemoryRepo {
    async fn load(&self, _id: u64, _delay: Duration) -> SpringResult<String> {
        Ok("value".to_string())
    }
}

#[aspect(order = 1)]
pub struct TimingAspect;

impl TimingAspect {
    #[around("AsyncRepo.load")]
    pub(crate) async fn around(
        &self,
        pjp: &AsyncProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed_async().await
    }
}

pub struct Pool;

#[configuration]
pub struct InfraConfig;

impl InfraConfig {
    #[bean]
    pub(crate) fn pool(&self) -> Arc<Pool> {
        Arc::new(Pool)
    }
}

pub trait Filter: Send + Sync {
    fn keep(&self, value: &str) -> bool;
}

#[service(name = "trimFilter")]
pub struct TrimFilter;

impl Filter for TrimFilter {
    fn keep(&self, _value: &str) -> bool {
        true
    }
}

#[service(name = "markFilter")]
pub struct MarkFilter;

impl Filter for MarkFilter {
    fn keep(&self, _value: &str) -> bool {
        true
    }
}

#[service]
pub struct Pipeline {
    #[inject(beans = "trimFilter,*,markFilter")]
    pub(crate) filters: Vec<Arc<dyn Filter>>,
    #[inject]
    pub(crate) repo: spring::Lazy<dyn AsyncRepo>,
}
"#;

#[test]
fn generated_proxies_pass_cargo_check() {
    let fixture = tempfile::tempdir().unwrap();
    write_fixture(fixture.path(), PROXY_FIXTURE);

    let manifest = fixture.path().join("Cargo.toml");
    let manifest_os = manifest.as_os_str();
    let (ok, stdout, stderr) =
        run_cli(&["generate".as_ref(), "--manifest-path".as_ref(), manifest_os]);
    assert!(ok, "generate failed\nstdout:\n{stdout}\nstderr:\n{stderr}");

    // Reuse the workspace target directory so the dependency artifacts are
    // already warm; the fixture itself is the only new compilation unit.
    let output = Command::new("cargo")
        .arg("check")
        .arg("--offline")
        .arg("--quiet")
        .current_dir(fixture.path())
        .env("CARGO_TARGET_DIR", workspace_root().join("target"))
        .output()
        .expect("failed to spawn cargo check");
    assert!(
        output.status.success(),
        "generated proxies failed to compile\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let generated = fs::read_to_string(fixture.path().join("src/generated/mod.rs")).unwrap();
    assert!(generated.contains("LoudGreetingProxy"), "{generated}");
    assert!(generated.contains("MemoryRepoProxy"), "{generated}");
    assert!(generated.contains("async_trait"), "{generated}");
}

/// A sync advice on an async target method must stay a generation-time E0034;
/// the pairing check runs before any code is written.
#[test]
fn mismatched_async_pairing_is_rejected_before_writing() {
    let fixture = tempfile::tempdir().unwrap();
    let source = r#"
use spring::prelude::*;

#[spring::async_trait]
pub trait AsyncRepo: Send + Sync {
    async fn load(&self, id: u64) -> SpringResult<String>;
}

#[service]
pub struct MemoryRepo;

#[spring::async_trait]
impl AsyncRepo for MemoryRepo {
    async fn load(&self, _id: u64) -> SpringResult<String> {
        Ok("value".to_string())
    }
}

#[aspect(order = 1)]
pub struct SyncTimingAspect;

impl SyncTimingAspect {
    #[around("AsyncRepo.load")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#;
    write_fixture(fixture.path(), source);

    let manifest = fixture.path().join("Cargo.toml");
    let manifest_os = manifest.as_os_str();
    let (ok, stdout, stderr) =
        run_cli(&["check".as_ref(), "--manifest-path".as_ref(), manifest_os]);
    assert!(!ok, "`cargo spring check` should fail\nstdout:\n{stdout}");
    assert!(stderr.contains("E0034"), "expected E0034, got:\n{stderr}");
    assert!(
        !fixture.path().join("src/generated/mod.rs").exists(),
        "check must not write generated code"
    );
}

/// Cross-crate fixture: a real library crate exports a proxyable bean (with a
/// library-local advice and a `#[pre_destroy]` hook), the application weaves
/// its own advices around the imported bean. Both crates go through
/// `cargo spring generate` (library first — the documented order) and the
/// application must compile: the wrap proxy, the typed-factory call, the
/// destroy forwarding and the double advice chain all have to be valid Rust.
#[test]
fn cross_crate_advised_imports_pass_cargo_check() {
    let workspace = tempfile::tempdir().unwrap();
    let spring_path = workspace_root().join("crates").join("spring");
    let lock = fs::read_to_string(workspace_root().join("Cargo.lock")).unwrap();

    let library = workspace.path().join("fake-lib");
    write(
        &library.join("Cargo.toml"),
        &format!(
            r#"[package]
name = "fake-lib"
version = "0.1.0"
edition = "2021"

[package.metadata.spring]
metadata = "src/generated/beans.json"

[dependencies]
spring = {{ path = {:?} }}
"#,
            spring_path.display().to_string()
        ),
    );
    write(
        &library.join("src/lib.rs"),
        r#"pub mod generated;

use spring::prelude::*;

pub trait Storage: Send + Sync {
    fn read(&self, key: &str) -> SpringResult<String>;
}

#[repository(name = "libStorage")]
pub struct MemStorage {
    #[value("lib.prefix", default = "lib")]
    pub(crate) prefix: String,
}

impl Storage for MemStorage {
    fn read(&self, key: &str) -> SpringResult<String> {
        Ok(format!("{}::{key}", self.prefix))
    }
}

impl MemStorage {
    #[pre_destroy]
    pub(crate) fn shutdown(&self) -> SpringResult<()> {
        Ok(())
    }
}

#[aspect(order = 5)]
pub struct LibTimingAspect;

impl LibTimingAspect {
    #[around("Storage.read")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#,
    );

    let app = workspace.path().join("app");
    write(
        &workspace.path().join("Cargo.toml"),
        r#"[workspace]
members = ["fake-lib", "app"]
resolver = "2"
"#,
    );
    write(&workspace.path().join("Cargo.lock"), &lock);
    write(
        &app.join("Cargo.toml"),
        &format!(
            r#"[package]
name = "fake-app"
version = "0.1.0"
edition = "2021"

[dependencies]
spring = {{ path = {:?} }}
fake-lib = {{ path = "../fake-lib" }}
"#,
            spring_path.display().to_string()
        ),
    );
    write(
        &app.join("src/beans.rs"),
        r#"use spring::prelude::*;

#[service]
pub struct AppConsumer {
    #[inject]
    pub(crate) storage: Arc<dyn fake_lib::Storage>,
}

#[aspect(order = 1)]
pub struct AppUppercaseAspect;

impl AppUppercaseAspect {
    #[before("Storage.read")]
    pub(crate) fn before(&self, _join_point: &JoinPoint) {}

    #[around("Storage.read")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#,
    );
    write(
        &app.join("src/main.rs"),
        "mod beans;\nmod generated;\n\nfn main() {}\n",
    );

    // Library first, application second: the app reads the schema 2
    // metadata the library just exported.
    let (ok, stdout, stderr) = run_cli(&[
        "generate".as_ref(),
        "--manifest-path".as_ref(),
        library.join("Cargo.toml").as_os_str(),
    ]);
    assert!(
        ok,
        "library generate failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let (ok, stdout, stderr) = run_cli(&[
        "generate".as_ref(),
        "--manifest-path".as_ref(),
        app.join("Cargo.toml").as_os_str(),
    ]);
    assert!(
        ok,
        "app generate failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let output = Command::new("cargo")
        .arg("check")
        .arg("--offline")
        .arg("--quiet")
        .current_dir(&app)
        .env("CARGO_TARGET_DIR", workspace_root().join("target"))
        .output()
        .expect("failed to spawn cargo check");
    assert!(
        output.status.success(),
        "cross-crate advised imports failed to compile\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let generated = fs::read_to_string(app.join("src/generated/mod.rs")).unwrap();
    // The app-side wrap proxy replaces the imported bean, chaining the app
    // advices outside the library proxy (which carries the library advice).
    assert!(generated.contains("MemStorageAppProxy"), "{generated}");
    assert!(
        generated.contains("__spring_imported_definition_fake_lib_lib_storage"),
        "{generated}"
    );
    assert!(
        generated.contains("::fake_lib::generated::__spring_typed_factory_0"),
        "{generated}"
    );
    assert!(
        generated.contains("::fake_lib::generated::__spring_typed_destroy_0"),
        "{generated}"
    );
    // The library itself gained the typed factory and destroy exports.
    let lib_generated = fs::read_to_string(library.join("src/generated/mod.rs")).unwrap();
    assert!(
        lib_generated.contains("pub fn __spring_typed_factory_0"),
        "{lib_generated}"
    );
    assert!(
        lib_generated.contains("pub fn __spring_typed_destroy_0"),
        "{lib_generated}"
    );
}
