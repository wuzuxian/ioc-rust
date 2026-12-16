use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::async_rt;
use crate::bean::BeanDefinition;
use crate::dashboard::{DashboardOptions, DashboardServer};
use crate::lifecycle::{self, AppContext, AppContextInner, Server, StartedServers};
use crate::{Config, Container, SpringError, SpringResult};

/// Fluent application bootstrap.
///
/// Start-up runs the documented phases in order:
///
/// ```text
/// load configuration
///   -> build the container (beans are registered, nothing is instantiated)
///   -> refresh: create every non-lazy singleton
///   -> run runners in definition order
///   -> start servers in parallel behind a ready barrier
/// ```
///
/// Shutdown reverses the resource order: cancel the root context, stop servers,
/// wait for their threads, then destroy beans in reverse creation order.
pub struct SpringApplication {
    config_source: ConfigSource,
    profiles: Vec<String>,
    banner: Option<String>,
    definitions: Vec<BeanDefinition>,
    overrides: Vec<BeanDefinition>,
    properties: Vec<(String, String)>,
    dashboard: DashboardPreference,
    creation_timeout: Duration,
    shutdown_timeout: Option<Duration>,
    drain_timeout: Option<Duration>,
    runtime: Option<Handle>,
}

/// Where configuration files come from.
#[derive(Clone, Debug)]
enum ConfigSource {
    /// `./conf/app.*` when it exists, otherwise `./application.*`.
    Convention,
    File {
        path: PathBuf,
        required: bool,
    },
    Dir(PathBuf),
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
            config_source: ConfigSource::Convention,
            profiles: Vec::new(),
            banner: None,
            definitions: Vec::new(),
            overrides: Vec::new(),
            properties: Vec::new(),
            dashboard: DashboardPreference::Auto,
            creation_timeout: Duration::from_secs(30),
            shutdown_timeout: None,
            drain_timeout: None,
            runtime: None,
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
        self.config_source = ConfigSource::File {
            path: path.into(),
            required: true,
        };
        self
    }

    /// Loads the config file if it exists; otherwise starts with defaults.
    pub fn optional_config_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_source = ConfigSource::File {
            path: path.into(),
            required: false,
        };
        self
    }

    /// Loads `app.*` and `app-{profile}.*` from this directory, ignoring the
    /// `./conf` convention.
    pub fn config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_source = ConfigSource::Dir(dir.into());
        self
    }

    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profiles.push(profile.into());
        self
    }

    /// Activates several profiles; later profiles override earlier ones.
    pub fn profiles<I, S>(mut self, profiles: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.profiles.extend(profiles.into_iter().map(Into::into));
        self
    }

    /// Text printed when the application starts. `None` prints nothing.
    pub fn banner(mut self, banner: impl Into<String>) -> Self {
        self.banner = Some(banner.into());
        self
    }

    pub fn definitions(mut self, definitions: Vec<BeanDefinition>) -> Self {
        self.definitions = definitions;
        self
    }

    /// Replaces definitions by name (or appends new ones). Intended for tests
    /// that swap a real bean for a mock without touching the generated wiring.
    pub fn definitions_override(mut self, overrides: Vec<BeanDefinition>) -> Self {
        self.overrides = overrides;
        self
    }

    /// Sets a configuration value with the lowest precedence: files and
    /// environment variables still win.
    pub fn property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.properties.push((key.into(), value.into()));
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

    /// Caps how long shutdown waits for server threads. By default there is no
    /// limit, matching the documented design trade-off.
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = Some(timeout);
        self
    }

    /// Fallback drain budget for servers that do not declare their own
    /// [`crate::Server::drain_timeout`]: once a server exceeds the budget
    /// after `stop()`, shutdown abandons it (recording a `shutdown_timeout`
    /// event) and continues with the rest.
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = Some(timeout);
        self
    }

    /// Runs every async feature of the framework (async bean factories,
    /// [`crate::AsyncRunner`]/[`crate::AsyncServer`], async web handlers) on
    /// this tokio runtime instead of the built-in shared one. Typical use:
    /// `SpringApplication::builder().runtime(tokio::runtime::Handle::current())`
    /// inside `#[tokio::main]`, so async beans and handlers share one runtime.
    pub fn runtime(mut self, handle: Handle) -> Self {
        self.runtime = Some(handle);
        self
    }

    /// Installs a `tracing` subscriber driven by `RUST_LOG` (default `info`)
    /// immediately — before the banner, configuration and container run — so
    /// container start-up itself is logged. Requires the `tracing` feature
    /// (`spring = { features = ["tracing"] }`); a subscriber installed by the
    /// application is left untouched. Without the feature this method does
    /// not exist and no logging dependency is compiled in.
    #[cfg(feature = "tracing")]
    pub fn logging_from_env(self) -> Self {
        use tracing_subscriber::EnvFilter;
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_target(false)
            .try_init();
        self
    }

    /// Builds the context without instantiating eager singletons, running
    /// runners or starting servers. Useful for unit tests and embedding.
    pub fn build(self) -> SpringResult<Arc<Container>> {
        let config = self.load_config()?;
        let definitions = merged_definitions(self.definitions, self.overrides);
        Container::new(config, definitions)
            .map(|container| Arc::new(container.with_creation_timeout(self.creation_timeout)))
    }

    /// Runs the full start-up sequence and returns a handle to the running
    /// application.
    pub fn start(self) -> SpringResult<StartedApplication> {
        // Async bean factories, runners and servers all resolve through this
        // handle, so install the application's choice before anything runs.
        if let Some(handle) = self.runtime.clone() {
            async_rt::configure_runtime(handle);
        }
        if let Some(banner) = &self.banner {
            if !banner.is_empty() {
                println!("{banner}");
            }
        }
        let config = self.load_config()?;
        let dashboard_options = self.resolve_dashboard_options(&config)?;
        let definitions = merged_definitions(self.definitions, self.overrides);
        let container = Arc::new(
            Container::new(config, definitions)?.with_creation_timeout(self.creation_timeout),
        );

        register_ctrlc(container.context());

        if let Err(error) = container.refresh() {
            container.close();
            return Err(error);
        }

        if let Err(error) = run_runners(&container) {
            container.close();
            return Err(error);
        }

        let mut servers: Vec<(String, Arc<dyn Server>)> = Vec::new();
        let mut dashboard: Option<Arc<DashboardServer>> = None;

        if let Some(options) = dashboard_options {
            match DashboardServer::new(container.clone(), options) {
                Ok(server) => {
                    let server = Arc::new(server);
                    dashboard = Some(server.clone());
                    servers.push((server.name().to_string(), server));
                }
                Err(error) => {
                    container.close();
                    return Err(error);
                }
            }
        }

        for (name, hook) in container.server_hooks() {
            let instance = match container.get(&name) {
                Ok(instance) => instance,
                Err(error) => {
                    container.close();
                    return Err(error);
                }
            };
            if let Some(server) = hook(&instance) {
                servers.push((name, server));
            }
        }

        let started = match lifecycle::start_servers(&container, servers) {
            Ok(started) => started,
            Err(error) => {
                container.close();
                return Err(error);
            }
        };

        if !started.wait_ready() {
            for thread in &started.servers {
                let _ = thread.server.stop();
            }
            container.close();
            return Err(SpringError::server(
                "startup",
                "a server failed before reporting ready",
            ));
        }

        let dashboard_url = dashboard.map(|server| server.url().to_string());
        Ok(StartedApplication {
            container,
            servers: started,
            dashboard_url,
            shutdown_timeout: self.shutdown_timeout,
            drain_timeout: self.drain_timeout,
            finished: false,
        })
    }

    /// Alias for [`SpringApplication::start`]: non-blocking start-up that hands
    /// control back to the caller.
    pub fn run_async(self) -> SpringResult<StartedApplication> {
        self.start()
    }

    /// Starts the application, runs `f`, then blocks until Ctrl-C or a shutdown
    /// request arrives (regardless of whether the dashboard is enabled).
    pub fn run<F>(self, f: F) -> SpringResult<()>
    where
        F: FnOnce(&Container) -> SpringResult<()>,
    {
        let mut started = self.start()?;
        let result = f(&started.container);
        if result.is_ok() {
            started.wait_for_shutdown();
        }
        started.shutdown();
        result
    }

    /// Builds configuration with the documented precedence, lowest first:
    /// `property()` defaults, convention/file layer, profile overlays,
    /// `spring.config.import`, `SPRING_*` environment variables, then
    /// `-Dkey=value` command line args.
    ///
    /// Loading runs in two passes: the first reads the base layer only so a
    /// `spring.profiles.active` key declared in configuration can drive which
    /// profile files are merged in the second pass. Builder profiles keep
    /// priority; declared profiles are appended when missing. Only profiles
    /// from the configuration layers drive profile files — the final
    /// `SPRING_*`/CLI layer is applied afterwards and never retroactively
    /// loads profile files.
    fn load_config(&self) -> SpringResult<Config> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let bootstrap = Config::empty()
            .with_env("SPRING_")
            .with_cli_args(args.iter().cloned());
        let configured_dir = bootstrap
            .get_optional::<String>("spring.app.config.dir")
            .ok()
            .flatten()
            .map(PathBuf::from);

        let (mut base, base_dir) = self.load_file_layer(&configured_dir, &[])?;
        base.apply_imports(&base_dir)?;
        let mut profiles = self.profiles.clone();
        for profile in declared_profiles(&base) {
            if !profiles.contains(&profile) {
                profiles.push(profile);
            }
        }

        let (mut config, base_dir) = self.load_file_layer(&configured_dir, &profiles)?;
        config.apply_imports(&base_dir)?;
        // Reflect the merged set back so `on_profile` conditions see builder
        // and configuration declared profiles alike. The env/CLI layer below
        // can still override the key for condition evaluation (documented
        // boundary: that override never retroactively loads profile files).
        if !profiles.is_empty() {
            config.set(
                "spring.profiles.active",
                serde_json::Value::String(profiles.join(",")),
            );
        }
        Ok(config.with_env("SPRING_").with_cli_args(args))
    }

    /// Loads the `property()` defaults plus the file layer for `profiles`
    /// (base file, `{base}-{profile}` siblings, config dir). Imports,
    /// environment variables and CLI args are layered on top by the caller.
    fn load_file_layer(
        &self,
        configured_dir: &Option<PathBuf>,
        profiles: &[String],
    ) -> SpringResult<(Config, PathBuf)> {
        let mut config = Config::empty();
        for (key, value) in &self.properties {
            config.set_default_str(key, value);
        }
        if !self.properties.is_empty() {
            config.push_source("properties");
        }

        let base_dir = match &self.config_source {
            ConfigSource::File { path, required } => {
                if path.exists() {
                    config.merge_file(path)?;
                } else if *required {
                    return Err(SpringError::Io {
                        message: format!("configuration file `{}` does not exist", path.display()),
                    });
                }
                for profile in profiles {
                    let sibling = Config::path_for_profile(path, profile);
                    if sibling.exists() {
                        config.merge_file(&sibling)?;
                    }
                }
                path.parent().map(Path::to_path_buf).unwrap_or_default()
            }
            ConfigSource::Dir(dir) => {
                config.merge_config(Config::load_dir(dir, "app", profiles)?);
                dir.clone()
            }
            ConfigSource::Convention => {
                let dir = configured_dir.clone().or_else(|| {
                    let default = PathBuf::from("conf");
                    default.is_dir().then_some(default)
                });
                match dir {
                    Some(dir) => {
                        config.merge_config(Config::load_dir(&dir, "app", profiles)?);
                        dir
                    }
                    None => {
                        for extension in crate::config::supported_extensions() {
                            let path = PathBuf::from(format!("application.{extension}"));
                            if path.exists() {
                                config.merge_file(&path)?;
                            }
                            for profile in profiles {
                                let sibling = Config::path_for_profile(&path, profile);
                                if sibling.exists() {
                                    config.merge_file(&sibling)?;
                                }
                            }
                        }
                        PathBuf::from(".")
                    }
                }
            }
        };
        Ok((config, base_dir))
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

/// Reads `spring.profiles.active` from a configuration tree: either a
/// comma-separated string or a list of profile names. Empty entries are
/// dropped so a stray `spring.profiles.active = ""` stays a no-op.
fn declared_profiles(config: &Config) -> Vec<String> {
    let raw = match config.lookup("spring.profiles.active") {
        Some(serde_json::Value::String(raw)) => raw.clone(),
        Some(serde_json::Value::Array(items)) => {
            return items
                .iter()
                .filter_map(|item| item.as_str())
                .flat_map(|item| item.split(','))
                .map(|profile| profile.trim().to_string())
                .filter(|profile| !profile.is_empty())
                .collect();
        }
        _ => return Vec::new(),
    };
    raw.split(',')
        .map(|profile| profile.trim().to_string())
        .filter(|profile| !profile.is_empty())
        .collect()
}

/// Prepends the built-in definitions, then applies overrides by bean name.
pub(crate) fn merged_definitions(
    definitions: Vec<BeanDefinition>,
    overrides: Vec<BeanDefinition>,
) -> Vec<BeanDefinition> {
    let mut merged = lifecycle::builtin_definitions();
    merged.extend(definitions);
    for override_definition in overrides {
        match merged
            .iter_mut()
            .find(|definition| definition.name == override_definition.name)
        {
            Some(slot) => *slot = override_definition,
            None => merged.push(override_definition),
        }
    }
    merged
}

pub(crate) fn run_runners(container: &Arc<Container>) -> SpringResult<()> {
    let context = container.context().clone();
    for (name, hook) in container.runner_hooks() {
        let instance = container.get(&name)?;
        let Some(runner) = hook(&instance) else {
            continue;
        };
        container.events().emit(
            "runner_started",
            Some(name.clone()),
            format!("running runner `{name}`"),
        );
        if let Err(error) = runner.run(&context) {
            container
                .events()
                .emit("runner_failed", Some(name.clone()), error.to_string());
            return Err(SpringError::runner(name, error.to_string()));
        }
        container.events().emit(
            "runner_finished",
            Some(name.clone()),
            format!("runner `{name}` finished"),
        );
    }
    Ok(())
}

pub struct StartedApplication {
    container: Arc<Container>,
    servers: StartedServers,
    dashboard_url: Option<String>,
    shutdown_timeout: Option<Duration>,
    drain_timeout: Option<Duration>,
    finished: bool,
}

impl StartedApplication {
    pub fn context(&self) -> &Arc<Container> {
        &self.container
    }

    pub fn dashboard_url(&self) -> Option<&str> {
        self.dashboard_url.as_deref()
    }

    pub fn wait_for_shutdown(&self) {
        self.container.wait_for_shutdown();
    }

    /// Awaits a shutdown request without blocking the executor thread. The
    /// async counterpart of [`StartedApplication::wait_for_shutdown`], meant
    /// for `#[tokio::main]` entry points.
    pub async fn wait_for_shutdown_async(&self) {
        self.container.context().cancelled_async().await;
    }

    pub fn wait_for_shutdown_timeout(&self, timeout: Duration) -> bool {
        self.container.wait_for_shutdown_timeout(timeout)
    }

    /// Cancels the root context, stops every server, waits for each of them
    /// to drain within its budget (abandoning the ones that exceed it), joins
    /// the finished threads, then destroys beans in reverse creation order.
    /// Idempotent.
    pub fn shutdown(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;

        // Stage 1: cancel the root context so every `AppContext` waiter and
        // server loop sees the shutdown request.
        self.container.context().cancel();

        // Stage 2: ask every server to stop.
        for thread in &self.servers.servers {
            if let Err(error) = thread.server.stop() {
                self.container.events().emit(
                    "server_stop_failed",
                    Some(thread.name.clone()),
                    error.to_string(),
                );
            }
        }

        // Stage 3: wait for each server thread, with an independent drain
        // budget per server (its own `drain_timeout`, falling back to the
        // builder-level budget). Servers exceeding their budget are abandoned
        // — they keep the process's threads but no longer block shutdown —
        // and recorded with a `shutdown_timeout` event.
        let global_deadline = self
            .shutdown_timeout
            .map(|timeout| Instant::now() + timeout);
        let drain_deadlines: Vec<Option<Instant>> = self
            .servers
            .servers
            .iter()
            .map(|thread| {
                thread
                    .server
                    .drain_timeout()
                    .or(self.drain_timeout)
                    .map(|budget| Instant::now() + budget)
            })
            .collect();
        let mut pending: Vec<usize> = (0..self.servers.servers.len()).collect();
        while !pending.is_empty() {
            // Wake for whichever comes first: the next completion, the
            // earliest drain deadline, or the global shutdown timeout.
            let next_deadline = pending
                .iter()
                .filter_map(|index| drain_deadlines[*index])
                .min();
            let next_deadline = match (next_deadline, global_deadline) {
                (Some(drain), Some(global)) => Some(drain.min(global)),
                (drain, global) => drain.or(global),
            };
            let received = match next_deadline {
                None => self.servers.finished.recv().map_err(|_| ()),
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        Err(())
                    } else {
                        self.servers
                            .finished
                            .recv_timeout(deadline - now)
                            .map_err(|_| ())
                    }
                }
            };
            match received {
                Ok(index) => {
                    if let Some(thread) = self.servers.servers.get_mut(index) {
                        thread.done = true;
                    }
                    pending.retain(|pending_index| *pending_index != index);
                }
                Err(()) => {
                    let now = Instant::now();
                    let expired: Vec<usize> = pending
                        .iter()
                        .copied()
                        .filter(|index| {
                            drain_deadlines[*index]
                                .map(|deadline| deadline <= now)
                                .unwrap_or(false)
                        })
                        .collect();
                    if expired.is_empty() {
                        // Not a drain deadline: the global shutdown timeout
                        // gave up on every remaining server.
                        self.container.events().emit(
                            "shutdown_timeout",
                            None,
                            "server threads did not stop within the shutdown timeout",
                        );
                        break;
                    }
                    for index in expired {
                        let (name, budget_ms) = {
                            let thread = &self.servers.servers[index];
                            let budget = thread
                                .server
                                .drain_timeout()
                                .or(self.drain_timeout)
                                .map(|duration| duration.as_millis().to_string())
                                .unwrap_or_else(|| "none".to_string());
                            (thread.name.clone(), budget)
                        };
                        self.container.events().emit(
                            "shutdown_timeout",
                            Some(name),
                            format!(
                                "server did not stop within its drain budget of {budget_ms} ms"
                            ),
                        );
                        pending.retain(|pending_index| *pending_index != index);
                    }
                }
            }
        }

        // Stage 4: join the threads that finished; abandoned ones detach.
        for thread in &mut self.servers.servers {
            if !thread.done {
                continue;
            }
            if let Some(join) = thread.join.take() {
                let _ = join.join();
            }
        }

        // Stage 5: destroy beans in reverse creation order.
        self.container.close();
    }
}

impl Drop for StartedApplication {
    fn drop(&mut self) {
        self.shutdown();
    }
}

static CTRLC_REGISTRY: OnceLock<Mutex<Vec<Weak<AppContextInner>>>> = OnceLock::new();
static CTRLC_INSTALL: Once = Once::new();

fn register_ctrlc(context: &AppContext) {
    let registry = CTRLC_REGISTRY.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut states) = registry.lock() {
        states.retain(|weak| weak.strong_count() > 0);
        states.push(context.downgrade());
    }

    CTRLC_INSTALL.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            if let Some(registry) = CTRLC_REGISTRY.get() {
                if let Ok(states) = registry.lock() {
                    for weak in states.iter() {
                        if let Some(context) = AppContext::upgrade(weak) {
                            context.cancel();
                        }
                    }
                }
            }
        });
    });
}
