use std::fs;
use std::path::Path;

use spring_codegen::{generate, GenerationOutcome, GeneratorOptions, Severity};

fn project(beans_source: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("src")).unwrap();
    fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/main.rs"),
        "mod beans;\nfn main() {}\n",
    )
    .unwrap();
    fs::write(directory.path().join("src/beans.rs"), beans_source).unwrap();
    directory
}

fn outcome(directory: &tempfile::TempDir) -> GenerationOutcome {
    generate(&GeneratorOptions::new(directory.path()))
}

fn assert_error(outcome: &GenerationOutcome, code: &str) {
    assert!(outcome.code.is_none());
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error && diagnostic.code == code),
        "expected {code}, got: {:#?}",
        outcome.diagnostics
    );
}

fn write_output(directory: &tempfile::TempDir, code: &str) {
    let output = directory.path().join("src/generated/mod.rs");
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, code).unwrap();
}

const AOP_SOURCE: &str = r#"
use spring::prelude::*;

#[service]
pub struct Repository {
    #[value("repo.name", default = "Rustacean")]
    pub(crate) name: String,
}

pub trait Greeting: Send + Sync {
    fn greet(&self) -> SpringResult<String>;
}

#[service(name = "greeter")]
pub struct GreetingImpl {
    #[inject]
    pub(crate) repository: Arc<Repository>,
}

impl Greeting for GreetingImpl {
    fn greet(&self) -> SpringResult<String> {
        Ok(self.repository.name.clone())
    }
}

#[aspect(order = 3)]
pub struct LoggingAspect {
    #[inject]
    pub(crate) repository: Arc<Repository>,
}

impl LoggingAspect {
    #[around("Greeting.greet")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#;

#[test]
fn generates_ioc_aop_and_configuration_wiring() {
    let directory = project(AOP_SOURCE);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = outcome.code.expect("code should be generated");

    assert!(code.contains("pub struct GreetingImplProxy"), "{code}");
    assert!(code.contains("AdviceChain"), "{code}");
    assert!(code.contains("get_greeter"), "{code}");
    assert!(code.contains("repo.name"), "{code}");
    assert!(code.contains("Rustacean"), "{code}");
    assert!(
        code.contains("impl crate :: beans :: Greeting for GreetingImplProxy")
            || code.contains("impl crate::beans::Greeting for GreetingImplProxy")
    );
    assert_eq!(
        outcome
            .beans
            .iter()
            .find(|bean| bean.name == "greeter")
            .map(|bean| bean.proxied),
        Some(true)
    );
    assert_eq!(outcome.aspects.len(), 1);
    assert_eq!(outcome.aspects[0].pointcut, "Greeting.greet");
    // Sync advice metadata marks the advice as running on the sync chain.
    assert!(code.replace(' ', "").contains("is_async:false"), "{code}");
}

#[test]
fn missing_injection_target_is_reported() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Broken {
            #[inject]
            pub(crate) missing: Arc<NotDefined>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0222");
}

#[test]
fn detects_circular_dependencies_at_generation_time() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct A {
            #[inject]
            pub(crate) b: Arc<B>,
        }
        #[service]
        pub struct B {
            #[inject]
            pub(crate) a: Arc<A>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0230");
}

#[test]
fn lazy_edges_break_construction_cycles() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct A {
            #[inject]
            pub(crate) b: Lazy<B>,
        }
        #[service]
        pub struct B {
            #[inject]
            pub(crate) a: Lazy<A>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "a fully lazy cycle is legal: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(
        code.contains("::spring::lazy::PendingSlot<crate::beans::B>"),
        "{code}"
    );
    assert!(code.contains("ctx.defer_fill(Box::new("), "{code}");
    assert!(
        code.contains("__spring_slot.fill(__spring_dependency)"),
        "{code}"
    );

    // Lazy edges stay out of the creation graph: no bean depends on the
    // other for ordering, and the wiring report still names the target.
    let bean_a = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "a")
        .expect("bean a should exist");
    assert!(bean_a.dependencies.is_empty(), "{bean_a:?}");
    assert_eq!(bean_a.lazy_dependencies, vec!["b".to_string()]);
}

#[test]
fn lazy_injection_stays_rejected_on_prototype_beans() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Peer;

        #[service(scope = "prototype")]
        pub struct RequestScope {
            #[inject]
            pub(crate) peer: Lazy<Peer>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0215");
}

#[test]
fn lazy_injection_targets_are_recorded_for_the_wiring_report() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Peer;

        #[service]
        pub struct Holder {
            #[inject]
            pub(crate) peer: Lazy<Peer>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let report = outcome.report.expect("report should be generated");
    assert!(report.contains("(lazy)"), "{report}");
}

#[test]
fn definitions_and_metadata_carry_wiring_decisions() {
    let directory = project(
        r#"
        use spring::prelude::*;

        pub trait Repo: Send + Sync {
            fn save(&self) -> SpringResult<()>;
        }

        #[service]
        pub struct MemoryRepo;

        impl Repo for MemoryRepo {
            fn save(&self) -> SpringResult<()> {
                Ok(())
            }
        }

        #[service(name = "diskRepo", primary)]
        pub struct DiskRepo;

        impl Repo for DiskRepo {
            fn save(&self) -> SpringResult<()> {
                Ok(())
            }
        }

        #[service]
        pub struct Saver {
            #[inject]
            pub(crate) repo: Arc<dyn Repo>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("code should be generated"));

    // The definition records the full decision: two candidates, the primary
    // wins, and the reason explains why.
    assert!(
        code.contains("::spring::WiringInfo{owner:\"saver\".to_string()"),
        "{code}"
    );
    assert!(code.contains("site:\"field`repo`\".to_string()"), "{code}");
    assert!(
        code.contains("candidates:vec![\"diskRepo\".to_string(),\"memoryRepo\".to_string()]"),
        "{code}"
    );
    assert!(
        code.contains("selected:vec![\"diskRepo\".to_string()]"),
        "{code}"
    );
    assert!(
        code.contains("reason:\"primarycandidate\".to_string()"),
        "{code}"
    );

    // The exported beans.json contract carries the same decisions so
    // dependent applications keep the wiring story for imported beans.
    let metadata = outcome.metadata.expect("metadata should be generated");
    assert!(metadata.contains("\"wiring\""), "{metadata}");
    assert!(metadata.contains("\"primary candidate\""), "{metadata}");
}

#[test]
fn rejects_aop_on_methods_that_do_not_return_spring_result() {
    let directory = project(
        r#"
        use spring::prelude::*;
        pub trait Plain: Send + Sync {
            fn value(&self) -> String;
        }
        #[service]
        pub struct PlainImpl;
        impl Plain for PlainImpl {
            fn value(&self) -> String { "x".to_string() }
        }
        #[aspect]
        pub struct Aspect;
        impl Aspect {
            #[around("Plain.value")]
            pub(crate) fn around(
                &self,
                pjp: &ProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed()
            }
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0201");
}

#[test]
fn private_injected_fields_are_rejected() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Dependency;
        #[service]
        pub struct Broken {
            #[inject]
            repo: Arc<Dependency>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0017");
}

#[test]
fn config_properties_bind_a_prefix() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[configuration]
        #[config_properties(prefix = "app")]
        #[derive(serde::Deserialize)]
        pub struct Settings {
            pub name: String,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors());
    let code = outcome.code.unwrap();
    assert!(
        code.contains("bind :: < crate :: beans :: Settings > (\"app\")")
            || code.contains("bind::<crate::beans::Settings>(\"app\")")
    );
}

#[test]
fn generated_output_is_excluded_from_the_next_scan() {
    let directory = project(AOP_SOURCE);
    let first = outcome(&directory);
    let code = first.code.clone().unwrap();
    write_output(&directory, &code);
    let second = outcome(&directory);
    assert!(!second.has_errors(), "{:#?}", second.diagnostics);
    assert_eq!(second.beans.len(), first.beans.len());
    assert_eq!(
        second.code.as_deref().map(|code| code.len()),
        first.code.as_deref().map(|code| code.len())
    );
}

#[test]
fn unmatched_pointcut_warns_but_still_generates() {
    let directory = project(
        r#"
        use spring::prelude::*;
        pub trait Service: Send + Sync {
            fn run(&self) -> SpringResult<()>;
        }
        #[service]
        pub struct ServiceImpl;
        impl Service for ServiceImpl {
            fn run(&self) -> SpringResult<()> { Ok(()) }
        }
        #[aspect]
        pub struct Aspect;
        impl Aspect {
            #[before("NoSuchService.run")]
            pub(crate) fn before(&self, _join_point: &JoinPoint) {}
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    assert!(outcome
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == "W0200"));
    assert!(outcome.code.is_some());
}

#[test]
fn module_paths_are_qualified_for_nested_modules() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("src/domain")).unwrap();
    fs::write(
        directory.path().join("src/main.rs"),
        "mod domain;\nfn main() {}\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/domain/mod.rs"),
        "pub mod repo;\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/domain/repo.rs"),
        r#"
        use spring::prelude::*;
        #[repository]
        pub struct Repo {
            #[value("repo.url", default = "memory")]
            pub(crate) url: String,
        }
        "#,
    )
    .unwrap();
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = outcome.code.unwrap();
    assert!(
        code.contains("crate :: domain :: repo :: Repo")
            || code.contains("crate::domain::repo::Repo")
    );
}

#[test]
fn output_file_can_be_requested_explicitly() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Thing;
        "#,
    );
    let mut options = GeneratorOptions::new(directory.path());
    options.output = Path::new("build/spring_gen.rs").to_path_buf();
    let outcome = generate(&options);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    assert!(outcome.code.is_some());
}
#[test]
fn optional_dependencies_are_rendered_as_none_when_missing() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct OptionalConsumer {
            #[inject]
            pub(crate) missing: Option<Arc<Missing>>,
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = outcome.code.unwrap();
    assert!(code.contains("missing : None") || code.contains("missing: None"));
}

#[test]
fn constructor_injection_is_generated() {
    let directory = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct Repository;
        #[service]
        pub struct Consumer {
            repository: Arc<Repository>,
        }
        impl Consumer {
            #[autowired]
            pub(crate) fn new(repository: Arc<Repository>) -> Self {
                Self { repository }
            }
        }
        "#,
    );
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = outcome.code.unwrap();
    assert!(code.contains("Consumer :: new") || code.contains("Consumer::new"));
}

fn library_metadata(source: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let metadata = outcome.metadata.expect("metadata should be exported");
    let path = directory.path().join("src/generated/beans.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, metadata).unwrap();
    (directory, path)
}

#[test]
fn imports_library_beans_and_generates_cross_crate_injection() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;
        pub trait LibTrait: Send + Sync {
            fn value(&self) -> String;
        }
        #[service(name = "libBean")]
        pub struct LibImpl;
        impl LibTrait for LibImpl {
            fn value(&self) -> String { "lib".to_string() }
        }
        "#,
    );

    let app = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn LibTrait>,
        }
        "#,
    );
    let mut options = GeneratorOptions::new(app.path());
    options.imports = vec![spring_codegen::ImportSpec {
        crate_alias: "lib_alias".to_string(),
        metadata_path,
    }];
    let outcome = generate(&options);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    assert_eq!(outcome.imported.len(), 1);
    assert_eq!(outcome.imported[0].crate_alias, "lib_alias");
    let code = outcome.code.unwrap();
    assert!(
        code.contains(":: lib_alias :: generated :: definitions")
            || code.contains("::lib_alias::generated::definitions")
    );
    assert!(code.contains("libBean"));
    assert!(
        code.contains(":: lib_alias :: beans :: LibTrait")
            || code.contains("::lib_alias::beans::LibTrait")
    );
}

#[test]
fn local_and_imported_bean_name_collision_is_reported() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;
        #[service(name = "libBean")]
        pub struct LibImpl;
        "#,
    );
    let app = project(
        r#"
        use spring::prelude::*;
        #[service(name = "libBean")]
        pub struct LocalBean;
        "#,
    );
    let mut options = GeneratorOptions::new(app.path());
    options.imports = vec![spring_codegen::ImportSpec {
        crate_alias: "lib_alias".to_string(),
        metadata_path,
    }];
    let outcome = generate(&options);
    assert_error(&outcome, "E0311");
}

#[test]
fn non_public_library_beans_are_registered_but_not_injectable() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;
        pub trait LibTrait: Send + Sync {
            fn value(&self) -> String;
        }
        #[service(name = "libBean")]
        pub(crate) struct LibImpl;
        impl LibTrait for LibImpl {
            fn value(&self) -> String { "lib".to_string() }
        }
        "#,
    );
    let app = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn LibTrait>,
        }
        "#,
    );
    let mut options = GeneratorOptions::new(app.path());
    options.imports = vec![spring_codegen::ImportSpec {
        crate_alias: "lib_alias".to_string(),
        metadata_path,
    }];
    let outcome = generate(&options);
    assert_error(&outcome, "E0221");
}

#[test]
fn metadata_marks_public_traits_and_definitions_path() {
    let library = project(
        r#"
        use spring::prelude::*;
        pub trait LibTrait: Send + Sync {
            fn value(&self) -> String;
        }
        #[service(name = "libBean")]
        pub struct LibImpl;
        impl LibTrait for LibImpl {
            fn value(&self) -> String { "lib".to_string() }
        }
        "#,
    );
    let outcome = outcome(&library);
    let metadata: serde_json::Value =
        serde_json::from_str(&outcome.metadata.expect("metadata")).unwrap();
    assert_eq!(metadata["schema"], 2);
    assert_eq!(metadata["definitions_path"], "generated::definitions");
    assert_eq!(
        metadata["definition_builders"][0],
        "generated::__spring_definition_0"
    );
    let bean = &metadata["beans"][0];
    assert_eq!(bean["name"], "libBean");
    assert_eq!(bean["public"], true);
    assert_eq!(bean["traits"][0]["name"], "LibTrait");
    assert_eq!(bean["traits"][0]["path"], "beans::LibTrait");
    // Schema 2 carries trait signatures and typed factories for proxyable
    // public beans so applications can weave advices around them.
    let method = &bean["traits"][0]["methods"][0];
    assert_eq!(method["name"], "value");
    assert_eq!(method["spring_result"], false);
    assert_eq!(method["is_async"], false);
    assert_eq!(bean["typed_factory"], "generated::__spring_typed_factory_0");
}

#[test]
fn exported_proxy_types_are_used_for_cross_crate_injection() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;
        pub trait LibTrait: Send + Sync {
            fn run(&self) -> SpringResult<String>;
        }
        #[service(name = "libBean")]
        pub struct LibImpl;
        impl LibTrait for LibImpl {
            fn run(&self) -> SpringResult<String> { Ok("lib".to_string()) }
        }
        #[aspect]
        pub struct LibAspect;
        impl LibAspect {
            #[around("LibTrait.run")]
            pub(crate) fn around(
                &self,
                pjp: &ProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed()
            }
        }
        "#,
    );
    let app = project(
        r#"
        use spring::prelude::*;
        #[service]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn LibTrait>,
        }
        "#,
    );
    let mut options = GeneratorOptions::new(app.path());
    options.imports = vec![spring_codegen::ImportSpec {
        crate_alias: "lib_alias".to_string(),
        metadata_path,
    }];
    let outcome = generate(&options);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = outcome.code.unwrap();
    assert!(
        code.contains(":: lib_alias :: generated :: LibImplProxy")
            || code.contains("::lib_alias::generated::LibImplProxy")
    );
}

fn compact(code: &str) -> String {
    code.chars().filter(|ch| !ch.is_whitespace()).collect()
}

const LIFECYCLE_SOURCE: &str = r#"
use spring::prelude::*;

#[service]
pub struct Cache {
    #[value("cache.size", default = 8)]
    pub(crate) size: u32,
}

impl Cache {
    #[post_construct]
    pub(crate) fn warm(&self) {}

    #[pre_destroy]
    pub(crate) fn flush(&self) -> SpringResult<()> {
        Ok(())
    }
}

#[service]
pub struct Migrator;

impl spring::Runner for Migrator {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        let _ = ctx;
        Ok(())
    }
}

#[service]
pub struct Monitor;

impl spring::Server for Monitor {
    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        ready.trigger_and_wait();
        ctx.cancelled();
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}
"#;

#[test]
fn generates_pre_destroy_hook() {
    let directory = project(LIFECYCLE_SOURCE);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(code.contains("fn__spring_destroy_"), "{code}");
    assert!(code.contains("builder.destroy(__spring_destroy_"), "{code}");
    assert!(code.contains("SpringError::lifecycle"), "{code}");
    assert!(code.contains(".flush()"), "{code}");
}

#[test]
fn generates_runner_and_server_casters() {
    let directory = project(LIFECYCLE_SOURCE);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(code.contains("builder.runner(__spring_runner_"), "{code}");
    assert!(code.contains("builder.server(__spring_server_"), "{code}");
    assert!(
        code.contains("Arc<dyn::spring::Runner>") || code.contains("Arc<dyn::spring::Server>"),
        "{code}"
    );
}

#[test]
fn proxied_bean_gets_destroy_passthrough() {
    let source = r#"
use spring::prelude::*;

pub trait Greeting: Send + Sync {
    fn greet(&self) -> SpringResult<String>;
}

#[service(name = "greeter")]
pub struct GreetingImpl;

impl Greeting for GreetingImpl {
    fn greet(&self) -> SpringResult<String> {
        Ok("hi".to_string())
    }
}

impl GreetingImpl {
    #[pre_destroy]
    pub(crate) fn shutdown(&self) {}
}

#[aspect]
pub struct LoggingAspect;

impl LoggingAspect {
    #[before("Greeting.greet")]
    pub(crate) fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(code.contains("__spring_pre_destroy"), "{code}");
    assert!(code.contains("self.target.shutdown()"), "{code}");
}

#[test]
fn proxied_runner_is_rejected() {
    let source = r#"
use spring::prelude::*;

pub trait Greeting: Send + Sync {
    fn greet(&self) -> SpringResult<String>;
}

#[service(name = "greeter")]
pub struct GreetingImpl;

impl Greeting for GreetingImpl {
    fn greet(&self) -> SpringResult<String> {
        Ok("hi".to_string())
    }
}

impl Runner for GreetingImpl {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        let _ = ctx;
        Ok(())
    }
}

#[aspect]
pub struct LoggingAspect;

impl LoggingAspect {
    #[before("Greeting.greet")]
    pub(crate) fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0402");
}

#[test]
fn prototype_server_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service(scope = "prototype")]
pub struct Monitor;

impl spring::Server for Monitor {
    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        ready.trigger_and_wait();
        ctx.cancelled();
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0403");
}

#[test]
fn pre_destroy_rejects_mutable_receiver() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct Cache;

impl Cache {
    #[pre_destroy]
    pub(crate) fn flush(&mut self) {}
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0401");
}

const COLLECTION_SOURCE: &str = r#"
use std::collections::HashMap;
use spring::prelude::*;

pub trait Filter: Send + Sync {
    fn label(&self) -> &'static str;
}

#[service(name = "tracing")]
pub struct TracingFilter;
impl Filter for TracingFilter {
    fn label(&self) -> &'static str { "tracing" }
}

#[service(name = "auth")]
pub struct AuthFilter;
impl Filter for AuthFilter {
    fn label(&self) -> &'static str { "auth" }
}

#[service(name = "recovery")]
pub struct RecoveryFilter;
impl Filter for RecoveryFilter {
    fn label(&self) -> &'static str { "recovery" }
}

#[service]
pub struct Chain {
    #[inject(beans = "auth,*,recovery?")]
    pub(crate) filters: Vec<Arc<dyn Filter>>,
}

#[service]
pub struct Registry {
    #[inject]
    pub(crate) handlers: HashMap<String, Arc<dyn Filter>>,
}

#[service]
pub struct Ordered {
    #[inject]
    pub(crate) all: Vec<Arc<dyn Filter>>,
}
"#;

#[test]
fn collection_injection_orders_by_tag_and_name() {
    let directory = project(COLLECTION_SOURCE);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("code should be generated"));

    let chain = code
        .split("crate::beans::Chain")
        .nth(1)
        .expect("Chain factory should exist");
    let auth = chain.find("ctx.require(\"auth\")").expect("auth in chain");
    let tracing = chain
        .find("ctx.require(\"tracing\")")
        .expect("tracing in chain");
    let recovery = chain
        .find("ctx.require(\"recovery\")")
        .expect("recovery in chain");
    assert!(auth < tracing && tracing < recovery, "{chain}");

    // No tag: bean-name order, not declaration order.
    let ordered = code
        .split("crate::beans::Ordered")
        .nth(1)
        .expect("Ordered factory should exist");
    let auth = ordered.find("ctx.require(\"auth\")").unwrap();
    let recovery = ordered.find("ctx.require(\"recovery\")").unwrap();
    let tracing = ordered.find("ctx.require(\"tracing\")").unwrap();
    assert!(auth < recovery && recovery < tracing, "{ordered}");

    assert!(code.contains("std::collections::HashMap::from"), "{code}");
}

#[test]
fn collection_bean_qualifier_is_rejected() {
    let source = r#"
use std::collections::HashMap;
use spring::prelude::*;

#[service]
pub struct One;

#[service]
pub struct Holder {
    #[inject(bean = "one")]
    pub(crate) items: Vec<Arc<One>>,
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0252");
}

#[test]
fn collection_unknown_entry_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct One;

#[service]
pub struct Holder {
    #[inject(beans = "missing")]
    pub(crate) items: Vec<Arc<One>>,
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0250");
}

#[test]
fn collection_wildcard_must_appear_once() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct One;

#[service]
pub struct Holder {
    #[inject(beans = "*,*")]
    pub(crate) items: Vec<Arc<One>>,
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0251");
}

#[test]
fn constructor_parameters_can_bind_configuration() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct Repo;

#[service]
pub struct RedisClient {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) repo: Arc<Repo>,
}

impl RedisClient {
    #[autowired(value(host = "redis.host", default = "localhost"), value(port = "redis.port", default = 6379))]
    pub(crate) fn new(host: String, port: u16, repo: Arc<Repo>) -> Self {
        Self { host, port, repo }
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(
        code.contains("get_or_json::<String>(\"redis.host\""),
        "{code}"
    );
    assert!(code.contains("\"\\\"localhost\\\"\""), "{code}");
    assert!(code.contains("get_or_json::<u16>(\"redis.port\""), "{code}");
    assert!(code.contains("6379"), "{code}");
    assert!(code.contains("ctx.require(\"repo\")"), "{code}");

    let bean = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "redisClient")
        .expect("redisClient should be generated");
    assert!(bean.dependencies.contains(&"repo".to_string()), "{bean:?}");
}

#[test]
fn constructor_config_binding_to_unknown_parameter_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct RedisClient {
    pub(crate) host: String,
}

impl RedisClient {
    #[autowired(value(nope = "redis.host"))]
    pub(crate) fn new(host: String) -> Self {
        Self { host }
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0405");
}

const BEAN_METHOD_SOURCE: &str = r#"
use spring::prelude::*;

pub struct ConnectionPool {
    pub size: u32,
}

pub struct AuditSink;

#[service]
pub struct Repository;

#[configuration]
pub struct InfraConfig {
    #[value("infra.pool-size", default = 4)]
    pub(crate) pool_size: u32,
}

impl InfraConfig {
    #[bean(primary)]
    pub(crate) fn connection_pool(&self, repository: Arc<Repository>) -> Arc<ConnectionPool> {
        let _ = repository;
        Arc::new(ConnectionPool { size: self.pool_size })
    }

    #[bean(name = "auditSink", lazy)]
    pub(crate) fn audit(&self) -> SpringResult<Arc<AuditSink>> {
        Ok(Arc::new(AuditSink))
    }
}

#[service]
pub struct Consumer {
    #[inject]
    pub(crate) pool: Arc<ConnectionPool>,
}
"#;

#[test]
fn bean_methods_become_definitions_owned_by_their_configuration() {
    let directory = project(BEAN_METHOD_SOURCE);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );

    let pool = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "connectionPool")
        .expect("connectionPool should be generated");
    assert_eq!(pool.struct_name, "ConnectionPool");
    assert!(
        pool.dependencies.contains(&"infraConfig".to_string()),
        "{pool:?}"
    );
    assert!(
        pool.dependencies.contains(&"repository".to_string()),
        "{pool:?}"
    );

    let audit = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "auditSink")
        .expect("named bean method should be generated");
    assert_eq!(audit.struct_name, "AuditSink");

    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(code.contains("ctx.require(\"infraConfig\")"), "{code}");
    assert!(code.contains(".connection_pool("), "{code}");
    assert!(
        code.contains("SpringError::bean_creation(\"auditSink\""),
        "{code}"
    );
    assert!(code.contains("pubfnget_connection_pool("), "{code}");
    assert!(code.contains("pubfnget_audit_sink("), "{code}");
    // The product is injected by its concrete type.
    assert!(code.contains("ctx.require(\"connectionPool\")"), "{code}");
}

#[test]
fn bean_method_requires_a_configuration_parent() {
    let source = r#"
use spring::prelude::*;

pub struct Pool;

#[service]
pub struct Plain;

impl Plain {
    #[bean]
    pub(crate) fn pool(&self) -> Arc<Pool> {
        Arc::new(Pool)
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0413");
}

#[test]
fn bean_method_must_return_arc() {
    let source = r#"
use spring::prelude::*;

pub struct Pool;

#[configuration]
pub struct Config;

impl Config {
    #[bean]
    pub(crate) fn pool(&self) -> Pool {
        Pool
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0411");
}

#[test]
fn bean_method_must_take_shared_self() {
    let source = r#"
use spring::prelude::*;

pub struct Pool;

#[configuration]
pub struct Config;

impl Config {
    #[bean]
    pub(crate) fn pool() -> Arc<Pool> {
        Arc::new(Pool)
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0410");
}

#[test]
fn bean_method_name_collision_is_reported() {
    let source = r#"
use spring::prelude::*;

pub struct Pool;

#[configuration]
pub struct Config;

impl Config {
    #[bean(name = "shared")]
    pub(crate) fn pool(&self) -> Arc<Pool> {
        Arc::new(Pool)
    }
}

#[service(name = "shared")]
pub struct Other;
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0033");
}

#[test]
fn bean_method_on_proxied_configuration_is_rejected() {
    let source = r#"
use spring::prelude::*;

pub trait Ping: Send + Sync {
    fn ping(&self) -> SpringResult<()>;
}

pub struct Pool;

#[configuration]
pub struct Config;

impl Config {
    #[bean]
    pub(crate) fn pool(&self) -> Arc<Pool> {
        Arc::new(Pool)
    }
}

impl Ping for Config {
    fn ping(&self) -> SpringResult<()> {
        Ok(())
    }
}

#[aspect]
pub struct Tracer;

impl Tracer {
    #[before("Ping.ping")]
    pub(crate) fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0414");
}

#[test]
fn bean_method_accepts_lifecycle_trait_object_returns() {
    let source = r#"
use std::sync::Arc;

use async_trait::async_trait;
use spring::prelude::*;

pub struct GrpcServer;

#[async_trait]
impl AsyncServer for GrpcServer {
    async fn run(&self, _ctx: AppContext, _ready: ReadySignal) -> SpringResult<()> {
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}

#[configuration]
pub struct InfraConfig;

impl InfraConfig {
    #[bean]
    pub(crate) async fn grpc_server(&self) -> SpringResult<Arc<dyn AsyncServer>> {
        Ok(Arc::new(GrpcServer) as Arc<dyn AsyncServer>)
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );

    let bean = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "grpcServer")
        .expect("trait-object bean method should be generated");
    assert_eq!(bean.struct_name, "AsyncServer");

    let code = compact(&outcome.code.expect("code should be generated"));
    // The instance is stored as the sized `Arc<Arc<dyn AsyncServer>>`
    // wrapper (`Any` downcasts need `Sized`), so the server caster downcasts
    // to the wrapper, unwraps the trait object and wraps the adapter.
    assert!(
        code.contains("downcast::<std::sync::Arc<dyn::spring::AsyncServer>>()"),
        "{code}"
    );
    assert!(
        code.contains("std::sync::Arc::unwrap_or_clone(bean)"),
        "{code}"
    );
    assert!(code.contains("AsyncServerAdapter::new(bean)"), "{code}");
    assert!(
        code.contains("ctx.require(\"infraConfig\")"),
        "the parent configuration stays a dependency: {code}"
    );
    // The accessor hands out the trait object itself.
    assert!(
        code.contains("ctx.require::<std::sync::Arc<dyn::spring::AsyncServer>>"),
        "{code}"
    );
}

#[test]
fn bean_method_still_rejects_plain_trait_object_returns() {
    let source = r#"
use std::sync::Arc;

use spring::prelude::*;

pub trait Sink: Send + Sync {
    fn send(&self) -> SpringResult<()>;
}

#[configuration]
pub struct Config;

impl Config {
    #[bean]
    pub(crate) fn sink(&self) -> Arc<dyn Sink> {
        unimplemented!()
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0411");
}

const CONDITIONAL_SOURCE: &str = r#"
use spring::prelude::*;

#[service]
pub struct Always;

#[service]
#[conditional(property = "enable.cache")]
#[conditional(profile = "dev,local")]
pub struct Cache;

#[service]
#[conditional(property = "mode", value = "redis")]
pub struct RedisStore;

#[service]
#[conditional(any(property = "a", bean = "cache"))]
pub struct Either;

#[service]
#[conditional(all(property = "feature.x", not(profile = "prod")))]
pub struct Guarded;

#[service]
#[conditional(missing_bean = "RedisStore")]
#[conditional(single_bean = "Always")]
pub struct Fallback;

pub struct Pool;

#[configuration]
pub struct Infra;

impl Infra {
    #[bean]
    #[conditional(property = "enable.pool")]
    pub(crate) fn pool(&self) -> Arc<Pool> {
        Arc::new(Pool)
    }
}
"#;

#[test]
fn conditional_attributes_render_conditions() {
    let directory = project(CONDITIONAL_SOURCE);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));

    // Two #[conditional] attributes on one bean combine with AND.
    assert!(
        code.contains("::spring::all(vec![::spring::when(::spring::on_property(\"enable.cache\"))"),
        "{code}"
    );
    assert!(code.contains("on_profile([\"dev\",\"local\"])"), "{code}");
    assert!(
        code.contains("on_property(\"mode\").having_value(\"redis\")"),
        "{code}"
    );
    assert!(code.contains("::spring::any(vec!["), "{code}");
    assert!(code.contains("::spring::all(vec!["), "{code}");
    assert!(code.contains("::spring::not("), "{code}");
    assert!(code.contains("on_missing_bean(\"RedisStore\")"), "{code}");
    assert!(code.contains("on_single_bean(\"Always\")"), "{code}");

    // The #[bean] product inherits the condition written on its method.
    let pool = code
        .split("crate::beans::Pool")
        .nth(1)
        .expect("product factory should exist");
    assert!(pool.contains("on_property(\"enable.pool\")"), "{pool}");
}

#[test]
fn unknown_condition_keyword_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
#[conditional(bogus = "x")]
pub struct Thing;
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0420");
}

#[test]
fn conditional_without_arguments_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
#[conditional]
pub struct Thing;
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0420");
}

#[test]
fn standalone_value_condition_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
#[conditional(value = "prod")]
pub struct Thing;
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0420");
}

#[test]
fn wiring_report_lists_beans_and_decisions() {
    let directory = project(AOP_SOURCE);
    let outcome = outcome(&directory);
    let report = outcome.report.expect("report should be generated");

    assert!(report.starts_with("# Bean wiring report"), "{report}");
    assert!(report.contains("| `greeter` |"), "{report}");
    assert!(report.contains("## Injection decisions"), "{report}");
    assert!(report.contains("field `repository`"), "{report}");
    assert!(report.contains("only candidate"), "{report}");
    assert!(report.contains("## Aspects"), "{report}");
}

#[test]
fn wiring_report_explains_primary_selection() {
    let source = r#"
use spring::prelude::*;

pub trait Store: Send + Sync {
    fn name(&self) -> String;
}

#[service(name = "mainStore", primary)]
pub struct MainStore;

impl Store for MainStore {
    fn name(&self) -> String {
        "main".to_string()
    }
}

#[service(name = "backupStore")]
pub struct BackupStore;

impl Store for BackupStore {
    fn name(&self) -> String {
        "backup".to_string()
    }
}

#[service]
pub struct Client {
    #[inject]
    pub(crate) store: Arc<dyn Store>,
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let report = outcome.report.expect("report should be generated");

    let decision = report
        .lines()
        .find(|line| line.contains("field `store`"))
        .expect("store decision should be recorded");
    assert!(decision.contains("backupStore, mainStore"), "{decision}");
    assert!(decision.contains("| mainStore |"), "{decision}");
    assert!(decision.contains("primary candidate"), "{decision}");
}

const ROUTE_SOURCE: &str = r#"
use spring::prelude::*;

pub trait UserRepo: Send + Sync {
    fn find(&self, id: i64) -> SpringResult<String>;
}

#[service]
pub struct UserRepoImpl;

impl UserRepo for UserRepoImpl {
    fn find(&self, id: i64) -> SpringResult<String> {
        Ok(format!("user-{id}"))
    }
}

#[controller]
pub struct UserController {
    #[inject]
    pub(crate) repo: Arc<dyn UserRepo>,
}

impl UserController {
    #[get("/users/{id}")]
    pub fn get_user(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }

    #[post("/users", middleware = "loggingFilter")]
    pub fn create_user(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(201, "created"))
    }
}

#[service]
pub struct LoggingFilter;

impl Middleware for LoggingFilter {
    fn process(
        &self,
        request: Request,
        next: &dyn Fn(Request) -> SpringResult<Response>,
    ) -> SpringResult<Response> {
        next(request)
    }
}
"#;

#[test]
fn routes_generate_web_routes_bean() {
    let directory = project(ROUTE_SOURCE);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));

    assert!(code.contains("spring_web::RouteTable::builder"), "{code}");
    assert!(code.contains("RouteDef::get(\"/users/{id}\","), "{code}");
    assert!(code.contains("RouteDef::post(\"/users\","), "{code}");
    assert!(code.contains(".with_middleware"), "{code}");
    assert!(
        code.contains("Arc<dyn::spring_web::Middleware>=ctx.require"),
        "{code}"
    );
    assert!(
        code.contains("ctx.require::<crate::beans::UserController>(\"userController\")"),
        "{code}"
    );
    assert!(
        code.contains("ctx.require::<::spring_web::RouteTable>(\"webRoutes\")"),
        "{code}"
    );
    assert!(code.contains("get_web_routes"), "{code}");
}

#[test]
fn mixed_middleware_chains_dispatch_by_implemented_trait() {
    let source = r#"
use std::sync::Arc;

use async_trait::async_trait;
use spring::prelude::*;
use spring_web::prelude::*;

#[controller]
pub struct ReportController;

impl ReportController {
    #[get("/reports", middleware = "syncGuard, asyncGuard")]
    pub async fn get_report(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "report"))
    }
}

#[service]
pub struct SyncGuard;

impl Middleware for SyncGuard {
    fn process(
        &self,
        request: Request,
        next: &dyn Fn(Request) -> SpringResult<Response>,
    ) -> SpringResult<Response> {
        next(request)
    }
}

#[service]
pub struct AsyncGuard;

#[async_trait]
impl AsyncMiddleware for AsyncGuard {
    async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response> {
        next(request).await
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));

    // Each middleware bean resolves into the chain layer matching the trait
    // it implements.
    assert!(
        code.contains("Arc<dyn::spring_web::Middleware>=ctx.require::<crate::beans::SyncGuard>"),
        "{code}"
    );
    assert!(
        code.contains(
            "Arc<dyn::spring_web::AsyncMiddleware>=ctx.require::<crate::beans::AsyncGuard>"
        ),
        "{code}"
    );
    assert!(
        code.contains(".with_middleware(std::sync::Arc::clone(&__spring_mw_sync_guard))"),
        "{code}"
    );
    assert!(
        code.contains(".with_async_middleware(std::sync::Arc::clone(&__spring_mw_async_guard))"),
        "{code}"
    );
    // The async handler keeps its async registration.
    assert!(code.contains("RouteDef::get_async(\"/reports\","), "{code}");
    // Both middleware beans join the webRoutes dependencies.
    let web_routes = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "webRoutes")
        .expect("webRoutes should be generated");
    assert!(web_routes.dependencies.contains(&"syncGuard".to_string()));
    assert!(web_routes.dependencies.contains(&"asyncGuard".to_string()));
}

#[test]
fn wiring_report_lists_routes() {
    let directory = project(ROUTE_SOURCE);
    let outcome = outcome(&directory);
    let report = outcome.report.expect("report should be generated");

    assert!(report.contains("## Routes"), "{report}");
    assert!(report.contains("| GET | `/users/{id}` |"), "{report}");
    assert!(report.contains("| POST | `/users` |"), "{report}");
    assert!(report.contains("`loggingFilter`"), "{report}");
}

#[test]
fn route_on_non_controller_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct Thing;

impl Thing {
    #[get("/things")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0430");
}

#[test]
fn duplicate_routes_are_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct First;

impl First {
    #[get("/shared")]
    pub fn one(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}

#[controller]
pub struct Second;

impl Second {
    #[get("/shared")]
    pub fn two(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0432");
}

#[test]
fn invalid_route_path_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("no-leading-slash")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0431");
}

#[test]
fn invalid_route_handler_signature_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things")]
    pub fn list(&self) -> SpringResult<Response> {
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0433");
}

#[test]
fn missing_route_middleware_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things", middleware = "nope")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0434");
}

#[test]
fn route_middleware_without_trait_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things", middleware = "guard")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}

#[service]
pub struct Guard;
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0434");
}

const WS_SOURCE: &str = r#"
use std::sync::Arc;

use async_trait::async_trait;
use spring::prelude::*;
use spring_web::prelude::*;

#[controller]
pub struct ChatController;

impl ChatController {
    #[ws("/ws/chat")]
    pub async fn chat(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = request;
        while let Some(message) = session.recv().await {
            match message? {
                WsMessage::Text(text) => session.send(WsMessage::Text(text)).await?,
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    }

    #[ws("/ws/guarded", middleware = "wsGuard")]
    pub async fn guarded(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }

    #[get("/users/{id}")]
    pub fn get_user(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}

#[service]
pub struct WsGuard;

#[async_trait]
impl AsyncMiddleware for WsGuard {
    async fn process(&self, request: Request, next: AsyncNext) -> SpringResult<Response> {
        next(request).await
    }
}
"#;

#[test]
fn ws_routes_generate_ws_registrations() {
    let directory = project(WS_SOURCE);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("generated code"));

    // WS routes register through RouteDef::ws with a ws_handler_fn adapter
    // and keep the async session call chain.
    assert!(code.contains("RouteDef::ws(\"/ws/chat\""), "{code}");
    assert!(code.contains("spring_web::ws_handler_fn"), "{code}");
    assert!(
        code.contains(".chat(__spring_session,__spring_request).await"),
        "{code}"
    );
    // The middleware chain scopes to the handshake.
    assert!(code.contains("RouteDef::ws(\"/ws/guarded\""), "{code}");
    assert!(
        code.contains("Arc<dyn::spring_web::AsyncMiddleware>=ctx.require::<crate::beans::WsGuard>"),
        "{code}"
    );
    assert!(
        code.contains(".with_async_middleware(std::sync::Arc::clone(&__spring_mw_ws_guard))"),
        "{code}"
    );
    // The controller joins the webRoutes dependencies like an HTTP route.
    let web_routes = outcome
        .beans
        .iter()
        .find(|bean| bean.name == "webRoutes")
        .expect("webRoutes should be generated");
    assert!(web_routes
        .dependencies
        .contains(&"chatController".to_string()));
}

#[test]
fn wiring_report_lists_ws_routes() {
    let directory = project(WS_SOURCE);
    let outcome = outcome(&directory);
    let report = outcome.report.expect("report should be generated");

    assert!(report.contains("## Routes"), "{report}");
    assert!(report.contains("| WS | `/ws/chat` |"), "{report}");
    assert!(report.contains("| WS | `/ws/guarded` |"), "{report}");
    assert!(report.contains("| GET | `/users/{id}` |"), "{report}");
    assert!(report.contains("`wsGuard`"), "{report}");
}

#[test]
fn builtin_app_context_is_injectable() {
    let source = r#"
use std::sync::Arc;

use spring::prelude::*;

#[service]
pub struct SessionWatcher {
    #[inject]
    pub(crate) ctx: Arc<AppContext>,
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains("ctx.require::<::spring::AppContext>(\"appContext\")?"),
        "{code}"
    );
    // The decision is recorded in the wiring report.
    let report = outcome.report.expect("report");
    assert!(report.contains("appContext"), "{report}");
    assert!(report.contains("builtin context bean"), "{report}");
}

#[test]
fn ws_route_knobs_render_subprotocols_and_buffer_bound() {
    let source = r#"
use spring::prelude::*;
use spring_web::{WsMessage, WsSession};

#[controller]
pub struct Thing;

impl Thing {
    #[ws("/room", subprotocols = "chat.v1, chat.v2", max_write_buffer_size = 65536)]
    pub async fn room(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains(".with_subprotocols([\"chat.v1\".to_string(),\"chat.v2\".to_string()])"),
        "{code}"
    );
    assert!(code.contains(".with_max_write_buffer_size(65536"), "{code}");
}

#[test]
fn ws_only_arguments_on_an_http_route_are_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things", subprotocols = "chat.v1")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0431");
}

#[test]
fn unknown_route_argument_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things", nonsense = "x")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0431");
}

#[test]
fn ws_route_on_non_controller_is_rejected() {
    let source = r#"
use spring::prelude::*;
use spring_web::WsMessage;
use spring_web::WsSession;

#[service]
pub struct Thing;

impl Thing {
    #[ws("/things")]
    pub async fn list(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0430");
}

#[test]
fn ws_route_with_invalid_path_is_rejected() {
    let source = r#"
use spring::prelude::*;
use spring_web::{WsMessage, WsSession};

#[controller]
pub struct Thing;

impl Thing {
    #[ws("no-leading-slash")]
    pub async fn list(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0431");
}

#[test]
fn ws_route_conflicts_with_get_on_the_same_path() {
    let source = r#"
use spring::prelude::*;
use spring_web::{WsMessage, WsSession};

#[controller]
pub struct First;

impl First {
    #[get("/shared")]
    pub fn one(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }

    #[ws("/shared")]
    pub async fn two(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0432");
}

#[test]
fn two_ws_routes_on_the_same_path_conflict() {
    let source = r#"
use spring::prelude::*;
use spring_web::{WsMessage, WsSession};

#[controller]
pub struct Thing;

impl Thing {
    #[ws("/room")]
    pub async fn one(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }

    #[ws("/room")]
    pub async fn two(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0432");
}

#[test]
fn sync_ws_handler_is_rejected() {
    let source = r#"
use spring::prelude::*;
use spring_web::{WsMessage, WsSession};

#[controller]
pub struct Thing;

impl Thing {
    #[ws("/things")]
    pub fn list(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<()> {
        let _ = session;
        let _ = request;
        Ok(())
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0433");
}

#[test]
fn ws_handler_with_http_signature_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[ws("/things")]
    pub async fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0433");
}

#[test]
fn ws_handler_with_wrong_return_is_rejected() {
    let source = r#"
use spring::prelude::*;
use spring_web::{Response, WsMessage, WsSession};

#[controller]
pub struct Thing;

impl Thing {
    #[ws("/things")]
    pub async fn list(
        &self,
        mut session: Box<dyn WsSession>,
        request: Request,
    ) -> SpringResult<Response> {
        let _ = session;
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0433");
}

#[test]
fn double_route_annotation_is_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things")]
    #[post("/things")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    assert_error(&outcome(&directory), "E0435");
}

#[test]
fn bean_server_flag_emits_server_hook() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct Thing;

impl Thing {
    #[get("/things")]
    pub fn list(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}

#[configuration]
pub(crate) struct WebConfig {
    #[value("spring.http.server.addr", default = ":9090")]
    pub(crate) addr: String,
}

impl WebConfig {
    #[bean(server)]
    pub(crate) fn http_server(
        &self,
        routes: Arc<RouteTable>,
    ) -> SpringResult<Arc<AxumWebServer>> {
        let server = AxumWebServer::new(routes, &self.addr)?;
        Ok(Arc::new(server))
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));

    assert!(code.contains("builder.server(__spring_server_"), "{code}");
    assert!(
        code.contains("ctx.require::<::spring_web::RouteTable>(\"webRoutes\")"),
        "{code}"
    );
}

#[test]
fn async_bean_method_bridges_with_block_on() {
    let source = r#"
use spring::prelude::*;

pub struct RemoteClient;

#[configuration]
pub struct RemoteConfig;

impl RemoteConfig {
    #[bean]
    pub(crate) async fn remote_client(&self) -> SpringResult<Arc<RemoteClient>> {
        Ok(Arc::new(RemoteClient))
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains("::spring::async_rt::block_on(async{__spring_parent.remote_client().await})"),
        "{code}"
    );
}

#[test]
fn async_autowired_constructor_bridges_with_block_on() {
    let source = r#"
use spring::prelude::*;

#[component]
pub struct Client {
    pub(crate) connected: bool,
}

impl Client {
    #[autowired]
    pub(crate) async fn new() -> Self {
        Self { connected: true }
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains("::spring::async_rt::block_on(async{crate::beans::Client::new().await})"),
        "{code}"
    );
}

#[test]
fn async_route_uses_async_handler_registration() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct EchoController;

impl EchoController {
    #[get("/async/echo")]
    pub async fn echo(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }

    #[get("/sync/echo")]
    pub fn echo_sync(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains("RouteDef::get_async(\"/async/echo\","),
        "{code}"
    );
    assert!(code.contains("::spring_web::async_handler_fn("), "{code}");
    // The async closure must move an owned controller handle into the future.
    assert!(
        code.contains("asyncmove{__spring_controller.echo(__spring_request).await}"),
        "{code}"
    );
    assert!(code.contains("RouteDef::get(\"/sync/echo\","), "{code}");
    assert!(
        !code.contains("RouteDef::get_async(\"/sync/echo\","),
        "{code}"
    );
}

#[test]
fn async_runner_impl_becomes_runner_bean_with_adapter() {
    let source = r#"
use spring::prelude::*;
use async_trait::async_trait;

#[service]
pub struct Warmup;

#[async_trait]
impl AsyncRunner for Warmup {
    async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
        Ok(())
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(code.contains("builder.runner(__spring_runner_"), "{code}");
    assert!(
        code.contains("::spring::AsyncRunnerAdapter::new(bean)"),
        "{code}"
    );
}

#[test]
fn async_server_impl_becomes_server_bean_with_adapter() {
    let source = r#"
use spring::prelude::*;
use async_trait::async_trait;

#[service]
pub struct GrpcServer;

#[async_trait]
impl AsyncServer for GrpcServer {
    async fn run(&self, _ctx: AppContext, _ready: ReadySignal) -> SpringResult<()> {
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(code.contains("builder.server(__spring_server_"), "{code}");
    assert!(
        code.contains("::spring::AsyncServerAdapter::new(bean)"),
        "{code}"
    );
}

#[test]
fn async_post_construct_and_pre_destroy_bridge_with_block_on() {
    let source = r#"
use spring::prelude::*;

#[service]
pub struct WarmedBean;

impl WarmedBean {
    #[post_construct]
    pub(crate) async fn warm_up(&self) -> SpringResult<()> {
        Ok(())
    }

    #[pre_destroy]
    pub(crate) async fn cool_down(&self) -> SpringResult<()> {
        Ok(())
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(!outcome.has_errors(), "{:#?}", outcome.diagnostics);
    let code = compact(&outcome.code.expect("generated code"));
    assert!(
        code.contains("::spring::async_rt::block_on(async{__spring_bean.warm_up().await})"),
        "{code}"
    );
    assert!(
        code.contains("::spring::async_rt::block_on(async{bean.cool_down().await})"),
        "{code}"
    );
}

#[test]
fn generic_bean_method_is_still_rejected() {
    let source = r#"
use spring::prelude::*;

pub struct Wrapper<T> {
    pub(crate) inner: T,
}

#[configuration]
pub struct Config;

impl Config {
    #[bean]
    pub(crate) fn make<T>(&self) -> Arc<Wrapper<T>> {
        unreachable!()
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0410");
}

#[test]
fn generic_route_handler_is_still_rejected() {
    let source = r#"
use spring::prelude::*;

#[controller]
pub struct EchoController;

impl EchoController {
    #[get("/echo")]
    pub fn echo<T>(&self, request: Request) -> SpringResult<Response> {
        let _ = request;
        Ok(Response::text(200, "ok"))
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0433");
}

#[test]
fn async_advice_on_sync_method_is_rejected_as_a_pairing_error() {
    let source = r#"
use spring::prelude::*;

pub trait Greeting: Send + Sync {
    fn greet(&self) -> SpringResult<String>;
}

#[service(name = "greeter")]
pub struct GreetingImpl;

impl Greeting for GreetingImpl {
    fn greet(&self) -> SpringResult<String> {
        Ok("hi".to_string())
    }
}

#[aspect]
pub struct LoggingAspect;

impl LoggingAspect {
    #[before("Greeting.greet")]
    pub(crate) async fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0034");
}

#[test]
fn async_trait_without_async_trait_attribute_stays_unsupported() {
    let source = r#"
use spring::prelude::*;

pub trait AsyncRepo: Send + Sync {
    async fn load(&self, id: u64) -> SpringResult<String>;
}

#[service(name = "repo")]
pub struct MemoryRepo;

impl AsyncRepo for MemoryRepo {
    async fn load(&self, _id: u64) -> SpringResult<String> {
        Ok("x".to_string())
    }
}

#[aspect]
pub struct LoggingAspect;

impl LoggingAspect {
    #[before("AsyncRepo.load")]
    pub(crate) fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0200");
}

#[test]
fn sync_advice_on_async_method_is_rejected_as_a_pairing_error() {
    let source = r#"
use spring::prelude::*;

#[async_trait::async_trait]
pub trait AsyncRepo: Send + Sync {
    async fn load(&self, id: u64) -> SpringResult<String>;
}

#[service(name = "repo")]
pub struct MemoryRepo;

#[async_trait::async_trait]
impl AsyncRepo for MemoryRepo {
    async fn load(&self, _id: u64) -> SpringResult<String> {
        Ok("x".to_string())
    }
}

#[aspect]
pub struct LoggingAspect;

impl LoggingAspect {
    #[before("AsyncRepo.load")]
    pub(crate) fn before(&self, _jp: &JoinPoint) {}
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert_error(&outcome, "E0034");
}

#[test]
fn async_around_advice_proxies_async_trait_with_async_chain() {
    let source = r#"
use spring::prelude::*;

#[async_trait::async_trait]
pub trait AsyncRepo: Send + Sync {
    async fn load(&self, id: u64) -> SpringResult<String>;
    async fn exists(&self, id: u64) -> SpringResult<bool>;
}

#[service(name = "repo")]
pub struct MemoryRepo;

#[async_trait::async_trait]
impl AsyncRepo for MemoryRepo {
    async fn load(&self, _id: u64) -> SpringResult<String> {
        Ok("value".to_string())
    }
    async fn exists(&self, _id: u64) -> SpringResult<bool> {
        Ok(true)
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
        let result = pjp.proceed_async().await?;
        Ok(result)
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));

    // The proxy impl is desugared by the re-exported async_trait attribute.
    assert!(code.contains("#[::spring::async_trait]"), "{code}");
    // The advised async method runs through the async chain.
    assert!(
        code.contains("self.async_chain.invoke(&__spring_join_point,&__spring_next).await"),
        "{code}"
    );
    // The unadvised async method stays a passthrough.
    assert!(
        code.contains("exists(self.target.as_ref(),id).await"),
        "{code}"
    );
    // The factory wires both chains; the async adapter lands in the async one.
    assert!(
        code.contains("::spring::aop::AsyncAdviceChain::new(__spring_async_advices)"),
        "{code}"
    );
    assert!(
        code.contains("asstd::sync::Arc<dyn::spring::aop::AsyncAdvice>"),
        "{code}"
    );
    // Advice metadata still records the advice for the dashboard.
    assert_eq!(outcome.aspects.len(), 1);
    let metadata = outcome.metadata.expect("metadata should be generated");
    assert!(metadata.contains("TimingAspect"), "{metadata}");
    // Async advice metadata carries the async marker for the dashboard.
    assert!(
        code.contains("is_async:true"),
        "advice metadata should record is_async: true; {code}"
    );
}

const CONFLICT_REPO_SOURCE: &str = r#"
use spring::prelude::*;

pub trait Waiter: Send + Sync {
    fn wait(&self, delay: Duration) -> SpringResult<()>;
}

#[service]
pub struct FastWaiter;

impl Waiter for FastWaiter {
    fn wait(&self, _delay: Duration) -> SpringResult<()> {
        Ok(())
    }
}

#[aspect(order = 1)]
pub struct WaitAspect;

impl WaitAspect {
    #[around("Waiter.wait")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#;

/// A fixture where main.rs and beans.rs import the same name from different
/// paths — the ambiguity must surface as W0202 instead of silently picking
/// the first import.
#[test]
fn conflicting_use_imports_emit_w0202() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("src")).unwrap();
    fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/main.rs"),
        "mod beans;\n\nuse std::time::Duration;\n\nfn main() {}\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/beans.rs"),
        format!("use other_crate::Duration;\n{CONFLICT_REPO_SOURCE}"),
    )
    .unwrap();
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let warning = outcome
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == Severity::Warning && diagnostic.code == "W0202");
    let warning = warning.expect("W0202 should be reported for conflicting imports");
    assert!(
        warning.message.contains("`Duration`")
            && warning.message.contains("std::time::Duration")
            && warning.message.contains("other_crate::Duration"),
        "{:#?}",
        outcome.diagnostics
    );
    // The generated signature still resolves: the first scanned import wins,
    // so the proxy uses one of the two conflicting paths, never the bare name.
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(
        code.contains("std::time::Duration") || code.contains("other_crate::Duration"),
        "{code}"
    );
}

/// Identical paths in two files are not a conflict.
#[test]
fn identical_use_imports_do_not_warn() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("src")).unwrap();
    fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/main.rs"),
        "mod beans;\n\nuse std::time::Duration;\n\nfn main() {}\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/beans.rs"),
        format!("use std::time::Duration;\n{CONFLICT_REPO_SOURCE}"),
    )
    .unwrap();
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    assert!(
        outcome
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "W0202"),
        "{:#?}",
        outcome.diagnostics
    );
}

/// Writing the type as an explicit full path bypasses the import table
/// entirely and must keep working (and stay conflict-free).
#[test]
fn explicit_qualified_paths_ignore_use_imports() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("src")).unwrap();
    fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("src/main.rs"),
        "mod beans;\n\nuse std::time::Duration;\n\nfn main() {}\n",
    )
    .unwrap();
    let source = CONFLICT_REPO_SOURCE
        .replace("delay: Duration", "delay: std::time::Duration")
        .replace("_delay: Duration", "_delay: std::time::Duration");
    fs::write(directory.path().join("src/beans.rs"), source).unwrap();
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    assert!(
        outcome
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "W0202"),
        "{:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(code.contains("std::time::Duration"), "{code}");
}

/// Owned parameters are cloned inside the advice-chain closure so the
/// non-`move` closure keeps implementing `Fn` for non-`Copy` types. The
/// compile-level counterpart lives in cargo-spring's compile_proxy.rs.
#[test]
fn advised_method_clones_owned_parameters_in_next_closure() {
    let source = r#"
use spring::prelude::*;

pub trait Store: Send + Sync {
    fn save(&self, key: String, tag: &str) -> SpringResult<()>;
}

#[service]
pub struct MemoryStore;

impl Store for MemoryStore {
    fn save(&self, _key: String, _tag: &str) -> SpringResult<()> {
        Ok(())
    }
}

#[aspect(order = 1)]
pub struct StoreAspect;

impl StoreAspect {
    #[around("Store.save")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#;
    let directory = project(source);
    let outcome = outcome(&directory);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    // The owned `String` is cloned for the deferred call; the `&str` passes
    // through untouched.
    assert!(
        code.contains("save(self.target.as_ref(),key.clone(),tag)"),
        "{code}"
    );
}

// ---------------------------------------------------------------------------
// Cross-crate AOP (schema 2): application advices weaving into library beans.
// ---------------------------------------------------------------------------

const CROSS_LIB_SOURCE: &str = r#"
use spring::prelude::*;

pub trait LibTrait: Send + Sync {
    fn run(&self, input: &str) -> SpringResult<String>;
}

#[service(name = "libBean")]
pub struct LibImpl {
    #[value("lib.prefix", default = "lib")]
    pub(crate) prefix: String,
}

impl LibTrait for LibImpl {
    fn run(&self, input: &str) -> SpringResult<String> {
        Ok(format!("{}::{input}", self.prefix))
    }
}
"#;

const CROSS_APP_ADVICE_SOURCE: &str = r#"
use spring::prelude::*;

#[service(name = "appConsumer")]
pub struct AppConsumer {
    #[inject]
    pub(crate) lib: Arc<dyn LibTrait>,
}

#[aspect(order = 1)]
pub struct UppercaseAspect;

impl UppercaseAspect {
    #[around("LibTrait.run")]
    pub(crate) fn around(
        &self,
        pjp: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        pjp.proceed()
    }
}
"#;

fn imported_outcome(
    app: &tempfile::TempDir,
    alias: &str,
    metadata_path: &Path,
) -> GenerationOutcome {
    let mut options = GeneratorOptions::new(app.path());
    options.imports = vec![spring_codegen::ImportSpec {
        crate_alias: alias.to_string(),
        metadata_path: metadata_path.to_path_buf(),
    }];
    generate(&options)
}

/// Rewrites freshly generated schema 2 metadata into its schema 1 shape.
fn downgrade_to_schema1(metadata: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(metadata).unwrap();
    value["schema"] = serde_json::json!(1);
    value.as_object_mut().unwrap().remove("definition_builders");
    for bean in value["beans"].as_array_mut().unwrap() {
        for trait_entry in bean["traits"].as_array_mut().unwrap() {
            trait_entry.as_object_mut().unwrap().remove("methods");
        }
        bean.as_object_mut().unwrap().remove("typed_factory");
        bean.as_object_mut().unwrap().remove("destroy_fn");
    }
    serde_json::to_string(&value).unwrap()
}

#[test]
fn advised_imported_bean_generates_wrap_proxy_and_per_bean_assembly() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));

    // The app-side wrap proxy is generated and implements the library trait.
    assert!(code.contains("pubstructLibImplAppProxy"), "{code}");
    assert!(
        code.contains("impl::lib_alias::beans::LibTraitforLibImplAppProxy"),
        "{code}"
    );
    // The replacement factory constructs the original through the library
    // typed factory and chains the app advices around it.
    assert!(
        code.contains("::lib_alias::generated::__spring_typed_factory_0(ctx)?"),
        "{code}"
    );
    assert!(
        code.contains("Arc::downcast::<::lib_alias::beans::LibImpl>("),
        "{code}"
    );
    // Definitions switch to per-bean assembly: the advised bean gets the
    // replacement definition, and the library aggregate import disappears.
    assert!(
        code.contains("definitions.push(__spring_imported_definition_lib_alias_lib_bean());"),
        "{code}"
    );
    assert!(
        !code.contains("definitions.extend(::lib_alias::generated::definitions())"),
        "{code}"
    );
    // The advised bean is injected through the wrap proxy type, and the app
    // exposes its own accessor since the library typed accessor no longer
    // matches the stored type.
    assert!(
        code.contains("std::sync::Arc<LibImplAppProxy>=ctx.require(\"libBean\")?"),
        "{code}"
    );
    assert!(code.contains("pubfnget_lib_bean("), "{code}");
    // The app advice adapter joins the replacement factory's chain.
    assert!(
        code.contains("__SpringAdvice0_uppercase_aspect_around::new(ctx.require"),
        "{code}"
    );
}

#[test]
fn unadvised_imports_keep_aggregate_definitions() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let app = project(
        r#"
        use spring::prelude::*;

        #[service(name = "appConsumer")]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn LibTrait>,
        }
        "#,
    );
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    assert!(
        code.contains("definitions.extend(::lib_alias::generated::definitions());"),
        "{code}"
    );
    assert!(!code.contains("AppProxy"), "{code}");
    assert!(outcome.diagnostics.iter().all(|d| d.code != "W0200"));
}

#[test]
fn schema1_library_rejects_advice_with_e0312() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let schema1_path = metadata_path.with_file_name("beans.schema1.json");
    fs::write(
        &schema1_path,
        downgrade_to_schema1(&fs::read_to_string(&metadata_path).unwrap()),
    )
    .unwrap();
    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &schema1_path);
    assert_error(&outcome, "E0312");

    // Without advice the same schema 1 library keeps working.
    let plain_app = project(
        r#"
        use spring::prelude::*;

        #[service(name = "appConsumer")]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn LibTrait>,
        }
        "#,
    );
    let outcome = imported_outcome(&plain_app, "lib_alias", &schema1_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
}

#[test]
fn imported_only_matches_do_not_warn_w0200() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        outcome
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "W0200"),
        "{:#?}",
        outcome.diagnostics
    );
}

#[test]
fn async_advice_pairs_with_async_imported_trait() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;

        #[::spring::async_trait]
        pub trait AsyncLibTrait: Send + Sync {
            async fn load(&self, id: i64) -> SpringResult<String>;
        }

        #[service(name = "libBean")]
        pub struct LibImpl;

        #[::spring::async_trait]
        impl AsyncLibTrait for LibImpl {
            async fn load(&self, id: i64) -> SpringResult<String> {
                Ok(format!("lib-{id}"))
            }
        }
        "#,
    );
    let app = project(
        r#"
        use spring::prelude::*;

        #[service(name = "appConsumer")]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<dyn AsyncLibTrait>,
        }

        #[aspect(order = 1)]
        pub struct TimingAspect;

        impl TimingAspect {
            #[around("AsyncLibTrait.load")]
            pub(crate) async fn around(
                &self,
                pjp: &AsyncProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed_async().await
            }
        }
        "#,
    );
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    // Synthetic parameter names keep the reconstructed signature valid
    // under `#[async_trait]`; the async method rides the async chain.
    assert!(
        code.contains("asyncfnload(&self,__spring_arg_0:i64)"),
        "{code}"
    );
    assert!(
        code.contains("self.async_chain.invoke(&__spring_join_point,&__spring_next).await"),
        "{code}"
    );
}

#[test]
fn mismatched_async_pairing_on_imported_bean_is_e0034() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    // Sync library method paired with an async advice.
    let app = project(
        r#"
        use spring::prelude::*;

        #[aspect(order = 1)]
        pub struct WrongAspect;

        impl WrongAspect {
            #[around("LibTrait.run")]
            pub(crate) async fn around(
                &self,
                pjp: &AsyncProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed_async().await
            }
        }
        "#,
    );
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert_error(&outcome, "E0034");
}

#[test]
fn non_spring_result_imported_method_rejected_with_e0201() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let app = project(
        r#"
        use spring::prelude::*;

        #[aspect(order = 1)]
        pub struct UppercaseAspect;

        impl UppercaseAspect {
            #[around("LibTrait.run")]
            pub(crate) fn around(
                &self,
                pjp: &ProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed()
            }
        }
        "#,
    );
    // `LibTrait::run` in CROSS_LIB_SOURCE returns SpringResult; strip the
    // signature down to a plain `String` by regenerating library metadata
    // with a non-SpringResult trait method.
    let (_plain_library, plain_metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;

        pub trait LibTrait: Send + Sync {
            fn run(&self, input: &str) -> String;
        }

        #[service(name = "libBean")]
        pub struct LibImpl;

        impl LibTrait for LibImpl {
            fn run(&self, input: &str) -> String { input.to_string() }
        }
        "#,
    );
    let _ = metadata_path;
    let outcome = imported_outcome(&app, "lib_alias", &plain_metadata_path);
    assert_error(&outcome, "E0201");
}

#[test]
fn multi_trait_imported_bean_rejected_with_e0313() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;

        pub trait LibTrait: Send + Sync {
            fn run(&self, input: &str) -> SpringResult<String>;
        }

        pub trait SecondTrait: Send + Sync {
            fn measure(&self) -> SpringResult<u64>;
        }

        #[service(name = "libBean")]
        pub struct LibImpl;

        impl LibTrait for LibImpl {
            fn run(&self, input: &str) -> SpringResult<String> { Ok(input.to_string()) }
        }

        impl SecondTrait for LibImpl {
            fn measure(&self) -> SpringResult<u64> { Ok(1) }
        }
        "#,
    );
    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert_error(&outcome, "E0313");
}

#[test]
fn conditional_imported_bean_rebuilds_condition_in_replacement() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;

        pub trait LibTrait: Send + Sync {
            fn run(&self, input: &str) -> SpringResult<String>;
        }

        #[service(name = "libBean")]
        #[conditional(property = "enable.libFeature", value = "yes")]
        pub struct LibImpl;

        impl LibTrait for LibImpl {
            fn run(&self, input: &str) -> SpringResult<String> { Ok(input.to_string()) }
        }
        "#,
    );
    // The library metadata carries the condition descriptor.
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    assert_eq!(metadata["beans"][0]["condition"]["kind"], "property");
    assert_eq!(
        metadata["beans"][0]["condition"]["key"],
        "enable.libFeature"
    );
    assert_eq!(metadata["beans"][0]["condition"]["value"], "yes");

    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    // The replacement definition rebuilds the same condition.
    assert!(
        code.contains("on_property(\"enable.libFeature\").having_value(\"yes\")"),
        "{code}"
    );
}

#[test]
fn advised_imported_bean_rejects_concrete_injection() {
    let (_library, metadata_path) = library_metadata(CROSS_LIB_SOURCE);
    let app = project(
        r#"
        use spring::prelude::*;

        #[service(name = "appConsumer")]
        pub struct AppConsumer {
            #[inject]
            pub(crate) lib: Arc<LibImpl>,
        }

        #[aspect(order = 1)]
        pub struct UppercaseAspect;

        impl UppercaseAspect {
            #[around("LibTrait.run")]
            pub(crate) fn around(
                &self,
                pjp: &ProceedingJoinPoint<'_>,
            ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
                pjp.proceed()
            }
        }
        "#,
    );
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert_error(&outcome, "E0227");
}

#[test]
fn destroy_fn_is_forwarded_for_advised_imported_bean() {
    let (_library, metadata_path) = library_metadata(
        r#"
        use spring::prelude::*;

        pub trait LibTrait: Send + Sync {
            fn run(&self, input: &str) -> SpringResult<String>;
        }

        #[service(name = "libBean")]
        pub struct LibImpl;

        impl LibTrait for LibImpl {
            fn run(&self, input: &str) -> SpringResult<String> { Ok(input.to_string()) }
        }

        impl LibImpl {
            #[pre_destroy]
            pub(crate) fn shutdown(&self) -> SpringResult<()> { Ok(()) }
        }
        "#,
    );
    // The library exports a destroy passthrough alongside the typed factory.
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
    assert_eq!(
        metadata["beans"][0]["destroy_fn"],
        "generated::__spring_typed_destroy_0"
    );

    let app = project(CROSS_APP_ADVICE_SOURCE);
    let outcome = imported_outcome(&app, "lib_alias", &metadata_path);
    assert!(
        !outcome.has_errors(),
        "unexpected errors: {:#?}",
        outcome.diagnostics
    );
    let code = compact(&outcome.code.expect("code should be generated"));
    // The replacement definition forwards destruction through the wrap
    // proxy's erased inner handle.
    assert!(
        code.contains("__spring_imported_destroy_lib_alias_lib_bean"),
        "{code}"
    );
    assert!(
        code.contains(
            "::lib_alias::generated::__spring_typed_destroy_0(&__spring_proxy.inner_any)"
        ),
        "{code}"
    );
    assert!(
        code.contains("builder.destroy(__spring_imported_destroy_lib_alias_lib_bean)"),
        "{code}"
    );
}
