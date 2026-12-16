//! Test support: build a container from in-memory configuration without
//! starting runners, servers or the control panel.
//!
//! ```ignore
//! let app = TestContext::builder()
//!     .config_toml("[greeting]\nprefix = \"hi\"\n")?
//!     .definitions(generated::definitions())
//!     .override_definition(mock_repository())
//!     .build()?;
//! app.refresh()?;
//! let service = app.get::<GreetingServiceImpl>("greetingService")?;
//! ```
//!
//! Async runners and servers register the same way and are wrapped into the
//! same adapters application start-up uses, so `#[tokio::test]`s can drive
//! them directly (see [`TestContext::run_runners`]).

use std::any::Any;
use std::sync::Arc;

use crate::app::merged_definitions;
use crate::bean::{BeanDefinition, BeanInstance};
use crate::lifecycle::{
    AsyncRunner, AsyncRunnerAdapter, AsyncServer, AsyncServerAdapter, Runner, Server,
};
use crate::{Config, Container, SpringResult};

pub struct TestContext {
    container: Arc<Container>,
}

#[derive(Default)]
pub struct TestContextBuilder {
    config: Config,
    definitions: Vec<BeanDefinition>,
    overrides: Vec<BeanDefinition>,
}

impl TestContext {
    pub fn builder() -> TestContextBuilder {
        TestContextBuilder::default()
    }

    pub fn container(&self) -> &Arc<Container> {
        &self.container
    }

    /// Creates every non-lazy singleton, like application start-up does.
    pub fn refresh(&self) -> SpringResult<()> {
        self.container.refresh()
    }

    pub fn get<T: std::any::Any + Send + Sync>(&self, name: &str) -> SpringResult<Arc<T>> {
        self.container.require(name)
    }

    /// Runs the runner phase: registered runners (sync and async, the async
    /// ones through [`AsyncRunnerAdapter`]) execute in definition order and
    /// the first failure aborts. Call it from inside a multi-thread tokio
    /// runtime (e.g. `#[tokio::test(flavor = "multi_thread")]`) when async
    /// runners are registered.
    pub fn run_runners(&self) -> SpringResult<()> {
        crate::app::run_runners(&self.container)
    }

    /// Runs `#[pre_destroy]` hooks in reverse creation order.
    pub fn close(&self) {
        self.container.close();
    }
}

impl TestContextBuilder {
    pub fn config_toml(mut self, toml: &str) -> SpringResult<Self> {
        self.config = Config::from_toml_str(toml)?;
        Ok(self)
    }

    pub fn config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// Lowest-precedence configuration value, matching
    /// `SpringApplication::property`.
    pub fn property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.set_default_str(&key.into(), &value.into());
        self
    }

    pub fn definitions(mut self, definitions: Vec<BeanDefinition>) -> Self {
        self.definitions = definitions;
        self
    }

    /// Registers a one-shot [`Runner`] executed by [`TestContext::run_runners`].
    pub fn runner(mut self, name: impl Into<String>, runner: Arc<dyn Runner>) -> Self {
        self.definitions
            .push(runner_definition(name.into(), runner));
        self
    }

    /// Registers an [`AsyncRunner`]; the generated lifecycle machinery wraps
    /// it in [`AsyncRunnerAdapter`], exactly like application start-up.
    pub fn async_runner(mut self, name: impl Into<String>, runner: Arc<dyn AsyncRunner>) -> Self {
        self.definitions
            .push(async_runner_definition(name.into(), runner));
        self
    }

    /// Registers a long-running [`Server`] (it does not start here; only the
    /// definition and its lifecycle hook are registered).
    pub fn server(mut self, name: impl Into<String>, server: Arc<dyn Server>) -> Self {
        self.definitions
            .push(server_definition(name.into(), server));
        self
    }

    /// Registers an [`AsyncServer`] through [`AsyncServerAdapter`].
    pub fn async_server(mut self, name: impl Into<String>, server: Arc<dyn AsyncServer>) -> Self {
        self.definitions
            .push(async_server_definition(name.into(), server));
        self
    }

    /// Replaces a definition by name; used to swap real beans for mocks.
    pub fn override_definition(mut self, definition: BeanDefinition) -> Self {
        self.overrides.push(definition);
        self
    }

    pub fn overrides(mut self, overrides: Vec<BeanDefinition>) -> Self {
        self.overrides.extend(overrides);
        self
    }

    pub fn build(self) -> SpringResult<TestContext> {
        let definitions = merged_definitions(self.definitions, self.overrides);
        let container = Container::new(self.config, definitions)?;
        Ok(TestContext {
            container: Arc::new(container),
        })
    }
}

/// A bean definition whose instance *is* the lifecycle object. The handle is
/// stored as the sized wrapper `Arc<Arc<dyn Trait>>` (`Any` downcasts need a
/// `Sized` type), so the hook downcasts to the wrapper and unwraps the
/// payload.
fn runner_definition(name: String, runner: Arc<dyn Runner>) -> BeanDefinition {
    BeanDefinition::builder(name.clone())
        .type_name("Runner")
        .factory(move |_| Ok(Arc::new(runner.clone()) as Arc<dyn Any + Send + Sync>))
        .runner(move |instance: &BeanInstance| {
            instance
                .clone()
                .downcast::<Arc<dyn Runner>>()
                .ok()
                .map(Arc::unwrap_or_clone)
        })
        .build()
}

fn async_runner_definition(name: String, runner: Arc<dyn AsyncRunner>) -> BeanDefinition {
    BeanDefinition::builder(name.clone())
        .type_name("AsyncRunner")
        .factory(move |_| Ok(Arc::new(runner.clone()) as Arc<dyn Any + Send + Sync>))
        .runner(move |instance: &BeanInstance| {
            instance
                .clone()
                .downcast::<Arc<dyn AsyncRunner>>()
                .ok()
                .map(Arc::unwrap_or_clone)
                .map(|runner| Arc::new(AsyncRunnerAdapter::new(runner)) as Arc<dyn Runner>)
        })
        .build()
}

fn server_definition(name: String, server: Arc<dyn Server>) -> BeanDefinition {
    BeanDefinition::builder(name.clone())
        .type_name("Server")
        .factory(move |_| Ok(Arc::new(server.clone()) as Arc<dyn Any + Send + Sync>))
        .server(move |instance: &BeanInstance| {
            instance
                .clone()
                .downcast::<Arc<dyn Server>>()
                .ok()
                .map(Arc::unwrap_or_clone)
        })
        .build()
}

fn async_server_definition(name: String, server: Arc<dyn AsyncServer>) -> BeanDefinition {
    BeanDefinition::builder(name.clone())
        .type_name("AsyncServer")
        .factory(move |_| Ok(Arc::new(server.clone()) as Arc<dyn Any + Send + Sync>))
        .server(move |instance: &BeanInstance| {
            instance
                .clone()
                .downcast::<Arc<dyn AsyncServer>>()
                .ok()
                .map(Arc::unwrap_or_clone)
                .map(|server| Arc::new(AsyncServerAdapter::new(server)) as Arc<dyn Server>)
        })
        .build()
}
