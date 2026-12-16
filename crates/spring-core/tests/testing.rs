use std::sync::Arc;

use spring_core::{BeanDefinition, SpringApplication, TestContext};

fn string_bean(name: &str, value: &str) -> BeanDefinition {
    let value = value.to_string();
    BeanDefinition::builder(name)
        .type_name("String")
        .factory(move |_| Ok(Arc::new(value.clone())))
        .build()
}

#[test]
fn property_is_lowest_precedence() {
    let directory = tempfile::tempdir().unwrap();
    let config_path = directory.path().join("application.toml");
    std::fs::write(&config_path, "[server]\nport = 9090\n").unwrap();

    let container = SpringApplication::builder()
        .config_file(&config_path)
        .property("server.port", "8080")
        .property("server.host", "0.0.0.0")
        .build()
        .unwrap();

    assert_eq!(container.config().get::<u16>("server.port").unwrap(), 9090);
    assert_eq!(
        container.config().get::<String>("server.host").unwrap(),
        "0.0.0.0"
    );
    assert!(container
        .config()
        .sources()
        .contains(&"properties".to_string()));
}

#[test]
fn environment_beats_property() {
    std::env::set_var("SPRING_TESTING__PORT", "7000");
    let container = SpringApplication::builder()
        .disable_dashboard()
        .property("testing.port", "8080")
        .build()
        .unwrap();
    std::env::remove_var("SPRING_TESTING__PORT");

    assert_eq!(container.config().get::<u16>("testing.port").unwrap(), 7000);
}

#[test]
fn definitions_override_replaces_by_name() {
    let container = SpringApplication::builder()
        .disable_dashboard()
        .definitions(vec![string_bean("greeting", "real")])
        .definitions_override(vec![string_bean("greeting", "mock")])
        .build()
        .unwrap();

    let value = container.require::<String>("greeting").unwrap();
    assert_eq!(value.as_str(), "mock");
    assert_eq!(
        container
            .definitions()
            .iter()
            .filter(|definition| definition.name == "greeting")
            .count(),
        1
    );
}

#[test]
fn definitions_override_appends_unknown_names() {
    let container = SpringApplication::builder()
        .disable_dashboard()
        .definitions_override(vec![string_bean("extra", "added")])
        .build()
        .unwrap();

    let value = container.require::<String>("extra").unwrap();
    assert_eq!(value.as_str(), "added");
}

#[test]
fn test_context_builds_from_memory_without_servers() {
    let app = TestContext::builder()
        .config_toml("[greeting]\nprefix = \"hi\"\n")
        .unwrap()
        .property("greeting.suffix", "!")
        .definitions(vec![string_bean("greeting", "configured")])
        .build()
        .unwrap();

    app.refresh().unwrap();
    let value = app.get::<String>("greeting").unwrap();
    assert_eq!(value.as_str(), "configured");
    assert_eq!(
        app.container()
            .config()
            .get::<String>("greeting.prefix")
            .unwrap(),
        "hi"
    );
    assert_eq!(
        app.container()
            .config()
            .get::<String>("greeting.suffix")
            .unwrap(),
        "!"
    );
    app.close();
}

#[test]
fn test_context_can_swap_a_bean_for_a_mock() {
    let app = TestContext::builder()
        .definitions(vec![string_bean("repository", "postgres")])
        .override_definition(string_bean("repository", "in-memory"))
        .build()
        .unwrap();

    let value = app.get::<String>("repository").unwrap();
    assert_eq!(value.as_str(), "in-memory");
}

/// Async runners registered through the builder run through the same
/// `AsyncRunnerAdapter` application start-up uses — no hand-built
/// `BeanDefinition` needed. Requires the multi-thread flavor: the adapter
/// bridges with `block_on`, which parks a worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_runners_execute_through_test_context() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;
    use spring_core::lifecycle::{AppContext, AsyncRunner};
    use spring_core::SpringResult;
    use spring_core::TestContext;

    struct AsyncWarmup {
        ticks: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AsyncRunner for AsyncWarmup {
        async fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.ticks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    let ticks = Arc::new(AtomicUsize::new(0));
    let ctx = TestContext::builder()
        .async_runner(
            "warmup",
            Arc::new(AsyncWarmup {
                ticks: ticks.clone(),
            }),
        )
        .build()
        .unwrap();
    ctx.refresh().unwrap();
    ctx.run_runners().unwrap();
    assert_eq!(ticks.load(Ordering::SeqCst), 1);
    ctx.close();
}
