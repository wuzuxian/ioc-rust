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

use std::sync::Arc;

use crate::app::merged_definitions;
use crate::bean::BeanDefinition;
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
