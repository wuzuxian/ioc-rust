use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};
use std::time::Duration;

use crate::bean::BeanDefinition;
use crate::container::ShutdownState;
use crate::dashboard::{DashboardHandle, DashboardOptions};
use crate::{Config, Container, SpringResult};

/// Fluent application bootstrap. Build a container with `build`, get a running
/// application (dashboard included) with `start`, or use `run` for the common
/// "start, execute, wait for Ctrl-C" flow.
pub struct SpringApplication {
    config_file: PathBuf,
    config_required: bool,
    profile: Option<String>,
    definitions: Vec<BeanDefinition>,
    dashboard: DashboardPreference,
    creation_timeout: Duration,
}

#[derive(Clone, Debug)]
enum DashboardPreference {
    Auto,
    Enabled(u16),
    Disabled,
}

impl Default for SpringApplication {
    fn default() -> Self {
        Self {
            config_file: PathBuf::from("application.toml"),
            config_required: false,
            profile: None,
            definitions: Vec::new(),
            dashboard: DashboardPreference::Auto,
            creation_timeout: Duration::from_secs(30),
        }
    }
}

impl SpringApplication {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn builder() -> Self {
        Self::default()
    }

    pub fn config_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_file = path.into();
        self.config_required = true;
        self
    }

    /// Loads the config file if it exists; otherwise starts with defaults.
    pub fn optional_config_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_file = path.into();
        self.config_required = false;
        self
    }

    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    pub fn definitions(mut self, definitions: Vec<BeanDefinition>) -> Self {
        self.definitions = definitions;
        self
    }

    pub fn dashboard(mut self, port: u16) -> Self {
        self.dashboard = DashboardPreference::Enabled(port);
        self
    }

    pub fn dashboard_from_config(mut self) -> Self {
        self.dashboard = DashboardPreference::Auto;
        self
    }

    pub fn disable_dashboard(mut self) -> Self {
        self.dashboard = DashboardPreference::Disabled;
        self
    }

    pub fn creation_timeout(mut self, timeout: Duration) -> Self {
        self.creation_timeout = timeout;
        self
    }

    /// Builds the context without instantiating eager singletons or starting the
    /// dashboard. Useful for unit tests and embedding.
    pub fn build(self) -> SpringResult<Arc<Container>> {
        let config = self.load_config()?;
        Container::new(config, self.definitions)
            .map(|container| Arc::new(container.with_creation_timeout(self.creation_timeout)))
    }

    /// Builds, starts the dashboard, refreshes eager singletons and returns a
    /// handle to the running application.
    pub fn start(self) -> SpringResult<StartedApplication> {
        let config = self.load_config()?;
        let dashboard_options = self.resolve_dashboard_options(&config)?;
        let container = Arc::new(
            Container::new(config, self.definitions)?.with_creation_timeout(self.creation_timeout),
        );

        let dashboard = match dashboard_options {
            Some(options) => Some(container.start_dashboard(options)?),
            None => None,
        };

        register_ctrlc(container.shutdown_state());

        if let Err(error) = container.refresh() {
            if let Some(dashboard) = dashboard {
                dashboard.stop();
            }
            return Err(error);
        }

        Ok(StartedApplication {
            container,
            dashboard,
        })
    }

    /// Starts the application, runs `f`, then (when the dashboard is active)
    /// blocks until Ctrl-C or `POST /api/shutdown` is received.
    pub fn run<F>(self, f: F) -> SpringResult<()>
    where
        F: FnOnce(&Container) -> SpringResult<()>,
    {
        let mut started = self.start()?;
        let result = f(&started.container);
        if result.is_ok() && started.dashboard.is_some() {
            started.container.wait_for_shutdown();
        }
        started.shutdown();
        result
    }

    fn load_config(&self) -> SpringResult<Config> {
        let config = if self.config_required {
            Config::load(&self.config_file, self.profile.as_deref())?
        } else {
            Config::load_optional(&self.config_file, self.profile.as_deref())?
        };
        Ok(config.with_env("SPRING_"))
    }

    fn resolve_dashboard_options(&self, config: &Config) -> SpringResult<Option<DashboardOptions>> {
        let host = config
            .get_optional::<String>("spring.dashboard.host")?
            .unwrap_or_else(|| "127.0.0.1".to_string());

        match self.dashboard {
            DashboardPreference::Disabled => Ok(None),
            DashboardPreference::Enabled(port) => Ok(Some(DashboardOptions { host, port })),
            DashboardPreference::Auto => {
                let enabled = config
                    .get_optional::<bool>("spring.dashboard.enabled")?
                    .unwrap_or(false);
                if !enabled {
                    return Ok(None);
                }
                let port = config
                    .get_optional::<u16>("spring.dashboard.port")?
                    .unwrap_or(8090);
                Ok(Some(DashboardOptions { host, port }))
            }
        }
    }
}

pub struct StartedApplication {
    container: Arc<Container>,
    dashboard: Option<DashboardHandle>,
}

impl StartedApplication {
    pub fn context(&self) -> &Arc<Container> {
        &self.container
    }

    pub fn dashboard_url(&self) -> Option<&str> {
        self.dashboard.as_ref().map(DashboardHandle::url)
    }

    pub fn wait_for_shutdown(&self) {
        self.container.wait_for_shutdown();
    }

    pub fn wait_for_shutdown_timeout(&self, timeout: Duration) -> bool {
        self.container.wait_for_shutdown_timeout(timeout)
    }

    pub fn shutdown(&mut self) {
        self.container.request_shutdown();
        if let Some(dashboard) = self.dashboard.take() {
            dashboard.stop();
        }
        self.container.close();
    }
}

impl Drop for StartedApplication {
    fn drop(&mut self) {
        if let Some(dashboard) = self.dashboard.take() {
            dashboard.stop();
        }
    }
}

static CTRLC_REGISTRY: OnceLock<Mutex<Vec<Weak<ShutdownState>>>> = OnceLock::new();
static CTRLC_INSTALL: Once = Once::new();

fn register_ctrlc(state: Arc<ShutdownState>) {
    let registry = CTRLC_REGISTRY.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut states) = registry.lock() {
        states.retain(|weak| weak.strong_count() > 0);
        states.push(Arc::downgrade(&state));
    }

    CTRLC_INSTALL.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            if let Some(registry) = CTRLC_REGISTRY.get() {
                if let Ok(states) = registry.lock() {
                    for state in states.iter().filter_map(Weak::upgrade) {
                        state.request();
                    }
                }
            }
        });
    });
}
