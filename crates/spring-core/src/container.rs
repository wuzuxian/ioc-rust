use std::any::{type_name, Any, TypeId};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use crate::bean::{BeanDefinition, BeanInstance, RunnerHook, Scope, ServerHook};
use crate::condition::ConditionContext;
use crate::event::{now_ms, EventBus};
use crate::lifecycle::AppContext;
use crate::{Config, SpringError, SpringResult};

thread_local! {
    static CREATION_STACK: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub struct Container {
    config: Config,
    definitions: Vec<Arc<BeanDefinition>>,
    definition_index: HashMap<String, Arc<BeanDefinition>>,
    skipped: Vec<SkippedDefinition>,
    singletons: Mutex<HashMap<String, Arc<BeanCell>>>,
    creation_order: Mutex<Vec<String>>,
    prototype_stats: Mutex<HashMap<String, PrototypeStats>>,
    events: EventBus,
    context: AppContext,
    creation_timeout: Duration,
    /// Deferred fill steps registered by generated factories for
    /// `Lazy<T>` injection points; drained at the end of `refresh`, once
    /// every bean exists (the wiring phase that breaks lazy cycles).
    lazy_fills: Mutex<Vec<crate::lazy::LazyFill>>,
}

impl Container {
    pub fn new(config: Config, definitions: Vec<BeanDefinition>) -> SpringResult<Self> {
        let mut seen = HashSet::new();
        let mut definitions: Vec<Arc<BeanDefinition>> =
            definitions.into_iter().map(Arc::new).collect();

        for definition in &definitions {
            if definition.name.trim().is_empty() {
                return Err(SpringError::invalid_definition(
                    "a bean name must not be empty",
                ));
            }
            if !seen.insert(definition.name.clone()) {
                return Err(SpringError::invalid_definition(format!(
                    "duplicate bean name `{}`",
                    definition.name
                )));
            }
            if !definition.has_factory() {
                return Err(SpringError::invalid_definition(format!(
                    "bean `{}` has no factory; re-run `cargo spring generate`",
                    definition.name
                )));
            }
        }

        let definition_index: HashMap<String, Arc<BeanDefinition>> = definitions
            .iter()
            .map(|definition| (definition.name.clone(), definition.clone()))
            .collect();

        for definition in &definitions {
            for dependency in &definition.dependencies {
                if !definition_index.contains_key(dependency) {
                    return Err(SpringError::invalid_definition(format!(
                        "bean `{}` depends on unknown bean `{dependency}`",
                        definition.name
                    )));
                }
            }
            for aspect in &definition.aspects {
                if !definition_index.contains_key(aspect) {
                    return Err(SpringError::invalid_definition(format!(
                        "bean `{}` references unknown aspect `{aspect}`",
                        definition.name
                    )));
                }
            }
        }

        definitions.sort_by_key(|definition| definition.order);

        // Resolution phase: drop beans whose condition does not hold. Each
        // condition sees the configuration and the beans kept before it.
        let mut active: Vec<Arc<BeanDefinition>> = Vec::with_capacity(definitions.len());
        let mut skipped: Vec<SkippedDefinition> = Vec::new();
        for definition in definitions {
            if let Some(condition) = &definition.condition {
                let context = ConditionContext::new(&config, &definition.name, &active);
                if !condition.eval(&context) {
                    skipped.push(SkippedDefinition {
                        name: definition.name.clone(),
                        type_name: definition.type_name.clone(),
                        condition: condition.describe(),
                        source: definition.source.clone(),
                    });
                    continue;
                }
            }
            active.push(definition);
        }

        let definition_index: HashMap<String, Arc<BeanDefinition>> = active
            .iter()
            .map(|definition| (definition.name.clone(), definition.clone()))
            .collect();
        let definitions = active;

        let container = Self {
            config,
            definitions,
            definition_index,
            skipped,
            singletons: Mutex::new(HashMap::new()),
            creation_order: Mutex::new(Vec::new()),
            prototype_stats: Mutex::new(HashMap::new()),
            events: EventBus::new(4_000),
            context: AppContext::new(),
            creation_timeout: Duration::from_secs(30),
            lazy_fills: Mutex::new(Vec::new()),
        };

        for definition in &container.definitions {
            container.events.emit(
                "definition",
                Some(definition.name.clone()),
                format!(
                    "registered {} as {} ({})",
                    definition.name, definition.effective_type_name, definition.source
                ),
            );
        }
        for skipped in &container.skipped {
            container.events.emit(
                "bean_deleted",
                Some(skipped.name.clone()),
                format!(
                    "dropped {} ({}) because {} is not satisfied",
                    skipped.name, skipped.type_name, skipped.condition
                ),
            );
        }
        let sources = container.config.sources();
        container.events.emit(
            "config",
            None,
            if sources.is_empty() {
                "no configuration file loaded; using defaults".to_string()
            } else {
                format!("configuration loaded from {}", sources.join(", "))
            },
        );

        Ok(container)
    }

    pub fn with_creation_timeout(mut self, timeout: Duration) -> Self {
        self.creation_timeout = timeout;
        self
    }

    /// Registers a fill step to run at the end of `refresh`. Generated
    /// factories use this to resolve `Lazy<T>` targets after every bean
    /// exists; calling it outside the refresh phase leaves the step queued
    /// (and the slot unfilled), so lazy injection is singleton-only.
    pub fn defer_fill(&self, fill: crate::lazy::LazyFill) {
        lock(&self.lazy_fills).push(fill);
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    pub fn definitions(&self) -> &[Arc<BeanDefinition>] {
        &self.definitions
    }

    pub fn definition(&self, name: &str) -> SpringResult<Arc<BeanDefinition>> {
        if let Some(skipped) = self.skipped.iter().find(|skipped| skipped.name == name) {
            return Err(SpringError::condition_not_met(
                name,
                skipped.condition.clone(),
            ));
        }
        self.definition_index
            .get(name)
            .cloned()
            .ok_or_else(|| SpringError::MissingBean {
                name: name.to_string(),
            })
    }

    /// Definitions dropped by their condition, with the condition that failed.
    pub fn skipped(&self) -> &[SkippedDefinition] {
        &self.skipped
    }

    pub fn contains_definition(&self, name: &str) -> bool {
        self.definition_index.contains_key(name)
    }

    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    /// Eagerly instantiates every non-lazy singleton, failing fast.
    pub fn refresh(&self) -> SpringResult<()> {
        self.events
            .emit("startup", None, "application context refresh started");
        for definition in &self.definitions {
            if definition.scope == Scope::Singleton && !definition.lazy {
                if let Err(error) = self.get(&definition.name) {
                    self.events.emit(
                        "startup_failed",
                        Some(definition.name.clone()),
                        error.to_string(),
                    );
                    return Err(error);
                }
            }
        }
        // The wiring phase: every bean exists now, so `Lazy<T>` slots can
        // resolve their targets without tripping runtime cycles.
        let fills: Vec<crate::lazy::LazyFill> = {
            let mut pending = lock(&self.lazy_fills);
            std::mem::take(&mut *pending)
        };
        for fill in fills {
            if let Err(error) = fill(self) {
                self.events.emit(
                    "startup_failed",
                    None,
                    format!("lazy wiring failed: {error}"),
                );
                return Err(error);
            }
        }
        self.events.emit(
            "started",
            None,
            format!(
                "application context ready with {} bean definitions",
                self.definitions.len()
            ),
        );
        Ok(())
    }

    /// Fetches (or creates) a bean by name.
    pub fn get(&self, name: &str) -> SpringResult<BeanInstance> {
        if self.context.is_cancelled() {
            return Err(SpringError::Shutdown);
        }
        let definition = self.definition(name)?;
        match definition.scope {
            Scope::Singleton => self.get_singleton(definition),
            Scope::Prototype => self.create_prototype(&definition),
        }
    }

    pub fn require<T: Any + Send + Sync>(&self, name: &str) -> SpringResult<Arc<T>> {
        let instance = self.get(name)?;
        instance
            .downcast::<T>()
            .map_err(|_| SpringError::TypeMismatch {
                name: name.to_string(),
                expected: type_name::<T>().to_string(),
            })
    }

    pub fn get_by_type<T: Any + Send + Sync>(&self) -> SpringResult<Arc<T>> {
        let matches: Vec<&Arc<BeanDefinition>> = self
            .definitions
            .iter()
            .filter(|definition| definition.type_id == Some(TypeId::of::<T>()))
            .collect();

        match matches.len() {
            0 => Err(SpringError::NoBeanOfType {
                type_name: type_name::<T>().to_string(),
            }),
            1 => self.require(&matches[0].name),
            _ => {
                let primaries: Vec<&&Arc<BeanDefinition>> = matches
                    .iter()
                    .filter(|definition| definition.primary)
                    .collect();
                if primaries.len() == 1 {
                    self.require(&primaries[0].name)
                } else {
                    Err(SpringError::AmbiguousBean {
                        type_name: type_name::<T>().to_string(),
                        candidates: matches
                            .iter()
                            .map(|definition| definition.name.clone())
                            .collect(),
                    })
                }
            }
        }
    }

    pub fn get_optional_by_type<T: Any + Send + Sync>(&self) -> SpringResult<Option<Arc<T>>> {
        match self.get_by_type::<T>() {
            Ok(bean) => Ok(Some(bean)),
            Err(SpringError::NoBeanOfType { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn get_singleton(&self, definition: Arc<BeanDefinition>) -> SpringResult<BeanInstance> {
        let cell = self.singleton_cell(&definition.name);
        let deadline = Instant::now() + self.creation_timeout;

        loop {
            let mut state = lock(&cell.state);
            match &*state {
                CellState::Created(created) => {
                    cell.resolutions.fetch_add(1, Ordering::Relaxed);
                    return Ok(created.instance.clone());
                }
                CellState::Failed(message) => {
                    return Err(SpringError::BeanCreation {
                        name: definition.name.clone(),
                        message: format!("bean creation previously failed: {message}"),
                    });
                }
                CellState::Creating(thread_id) => {
                    if *thread_id == thread::current().id() {
                        return Err(SpringError::CircularDependency {
                            path: current_creation_path(&definition.name),
                        });
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(SpringError::BeanState {
                            name: definition.name.clone(),
                            message: "timed out waiting for another thread to finish creating this singleton".to_string(),
                        });
                    }
                    let (guard, timeout) = cell
                        .condition
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = guard;
                    if timeout.timed_out() && matches!(*state, CellState::Creating(_)) {
                        return Err(SpringError::BeanState {
                            name: definition.name.clone(),
                            message: "timed out waiting for another thread to finish creating this singleton".to_string(),
                        });
                    }
                    continue;
                }
                CellState::Idle => {
                    *state = CellState::Creating(thread::current().id());
                    drop(state);

                    let guard = match CreationGuard::enter(&definition.name) {
                        Ok(guard) => guard,
                        Err(error) => {
                            let mut state = lock(&cell.state);
                            *state = CellState::Idle;
                            cell.condition.notify_all();
                            return Err(error);
                        }
                    };

                    self.events.emit(
                        "creating",
                        Some(definition.name.clone()),
                        format!(
                            "creating {} for bean `{}`",
                            definition.effective_type_name, definition.name
                        ),
                    );
                    let started = Instant::now();
                    let result = definition.create(self);
                    let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
                    drop(guard);

                    match result {
                        Ok(instance) => {
                            {
                                let mut state = lock(&cell.state);
                                *state = CellState::Created(CreatedBean {
                                    instance: instance.clone(),
                                    created_at: now_ms(),
                                    duration_ms,
                                });
                                cell.resolutions.store(1, Ordering::Relaxed);
                                cell.condition.notify_all();
                            }
                            lock(&self.creation_order).push(definition.name.clone());
                            self.events.emit_timed_wiring(
                                "created",
                                Some(definition.name.clone()),
                                format!(
                                    "{} ready for bean `{}`",
                                    definition.effective_type_name, definition.name
                                ),
                                duration_ms,
                                &definition.wiring,
                            );
                            return Ok(instance);
                        }
                        Err(error) => {
                            let message = error.to_string();
                            {
                                let mut state = lock(&cell.state);
                                *state = CellState::Failed(message.clone());
                                cell.condition.notify_all();
                            }
                            self.events.emit_timed(
                                "failed",
                                Some(definition.name.clone()),
                                message.clone(),
                                duration_ms,
                            );
                            return Err(error);
                        }
                    }
                }
            }
        }
    }

    fn create_prototype(&self, definition: &BeanDefinition) -> SpringResult<BeanInstance> {
        let guard = CreationGuard::enter(&definition.name)?;
        self.events.emit(
            "creating",
            Some(definition.name.clone()),
            format!(
                "creating prototype {} for bean `{}`",
                definition.effective_type_name, definition.name
            ),
        );
        let started = Instant::now();
        let result = definition.create(self);
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        drop(guard);

        let (message, count) = {
            let mut stats_map = lock(&self.prototype_stats);
            let stats = stats_map.entry(definition.name.clone()).or_default();
            match &result {
                Ok(_) => {
                    stats.created += 1;
                    stats.last_created_at = Some(now_ms());
                    stats.last_duration_ms = Some(duration_ms);
                    stats.last_error = None;
                    (
                        format!(
                            "prototype instance #{} for bean `{}`",
                            stats.created, definition.name
                        ),
                        stats.created,
                    )
                }
                Err(error) => {
                    stats.failed += 1;
                    stats.last_error = Some(error.to_string());
                    (error.to_string(), stats.created)
                }
            }
        };
        let kind = if result.is_ok() { "created" } else { "failed" };
        if result.is_ok() && !definition.wiring.is_empty() {
            self.events.emit_timed_wiring(
                kind,
                Some(definition.name.clone()),
                message,
                duration_ms,
                &definition.wiring,
            );
        } else {
            self.events
                .emit_timed(kind, Some(definition.name.clone()), message, duration_ms);
        }
        let _ = count;
        result
    }

    fn singleton_cell(&self, name: &str) -> Arc<BeanCell> {
        let mut singletons = lock(&self.singletons);
        singletons
            .entry(name.to_string())
            .or_insert_with(|| Arc::new(BeanCell::new()))
            .clone()
    }

    /// Drops the cached singleton and creates it again. Existing handles held by
    /// other code keep the old instance alive; new lookups see the new one.
    pub fn refresh_bean(&self, name: &str) -> SpringResult<BeanInstance> {
        let definition = self.definition(name)?;
        if definition.scope != Scope::Singleton {
            return Err(SpringError::BeanState {
                name: name.to_string(),
                message: "only singleton beans can be refreshed".to_string(),
            });
        }
        {
            let mut singletons = lock(&self.singletons);
            if let Some(cell) = singletons.get(name) {
                let state = lock(&cell.state);
                if matches!(*state, CellState::Creating(_)) {
                    return Err(SpringError::BeanState {
                        name: name.to_string(),
                        message: "bean is currently being created".to_string(),
                    });
                }
            }
            singletons.remove(name);
        }
        self.events.emit(
            "refresh",
            Some(name.to_string()),
            format!("refreshing singleton bean `{name}`"),
        );
        self.get(name)
    }

    /// Forces a lazy singleton (or prototype) to be instantiated now.
    pub fn instantiate(&self, name: &str) -> SpringResult<BeanInstance> {
        self.get(name)
    }

    pub fn request_shutdown(&self) {
        if self.context.is_cancelled() {
            return;
        }
        self.events
            .emit("shutdown_requested", None, "application shutdown requested");
        self.context.cancel();
    }

    pub fn is_shutdown_requested(&self) -> bool {
        self.context.is_cancelled()
    }

    pub fn wait_for_shutdown(&self) {
        self.context.cancelled();
    }

    pub fn wait_for_shutdown_timeout(&self, timeout: Duration) -> bool {
        self.context.wait_timeout(timeout)
    }

    pub fn context(&self) -> &AppContext {
        &self.context
    }

    /// Beans that implement [`crate::Runner`], in definition order.
    pub fn runner_hooks(&self) -> Vec<(String, RunnerHook)> {
        self.definitions
            .iter()
            .filter_map(|definition| {
                definition
                    .runner_hook()
                    .map(|hook| (definition.name.clone(), hook))
            })
            .collect()
    }

    /// Beans that implement [`crate::Server`], in definition order.
    pub fn server_hooks(&self) -> Vec<(String, ServerHook)> {
        self.definitions
            .iter()
            .filter_map(|definition| {
                definition
                    .server_hook()
                    .map(|hook| (definition.name.clone(), hook))
            })
            .collect()
    }

    /// Runs every `#[pre_destroy]` hook in reverse creation order and returns
    /// the beans whose hook failed. Safe to call more than once: the creation
    /// order is drained so a second call is a no-op.
    pub fn destroy_singletons(&self) -> Vec<String> {
        let order: Vec<String> = std::mem::take(&mut *lock(&self.creation_order));
        let mut failures = Vec::new();
        for name in order.into_iter().rev() {
            let Some(definition) = self.definition_index.get(&name).cloned() else {
                continue;
            };
            let Some(hook) = definition.destroy_hook() else {
                continue;
            };
            let instance = {
                let singletons = lock(&self.singletons);
                let Some(cell) = singletons.get(&name) else {
                    continue;
                };
                let state = lock(&cell.state);
                match &*state {
                    CellState::Created(created) => Some(created.instance.clone()),
                    _ => None,
                }
            };
            let Some(instance) = instance else {
                continue;
            };
            self.events.emit(
                "destroying",
                Some(name.clone()),
                format!("destroying bean `{name}`"),
            );
            match hook(&instance) {
                Ok(()) => {
                    self.events
                        .emit("destroyed", Some(name.clone()), "destroyed".to_string());
                }
                Err(error) => {
                    self.events
                        .emit("destroy_failed", Some(name.clone()), error.to_string());
                    failures.push(name);
                }
            }
        }
        failures
    }

    /// Destroys every created singleton then emits the `closed` event. Errors
    /// from `#[pre_destroy]` are reported but never block shutdown.
    pub fn close(&self) {
        self.destroy_singletons();
        self.events
            .emit("closed", None, "application context closed");
    }

    pub fn started_at_ms(&self) -> u64 {
        self.context.started_at_ms()
    }

    pub fn uptime_ms(&self) -> u64 {
        self.context.uptime_ms()
    }

    pub(crate) fn runtime_state(&self, definition: &BeanDefinition) -> RuntimeState {
        if definition.scope == Scope::Prototype {
            let stats = lock(&self.prototype_stats);
            return match stats.get(&definition.name) {
                Some(stats) => RuntimeState::Prototype {
                    created: stats.created,
                    failed: stats.failed,
                    last_created_at: stats.last_created_at,
                    last_duration_ms: stats.last_duration_ms,
                    last_error: stats.last_error.clone(),
                },
                None => RuntimeState::Prototype {
                    created: 0,
                    failed: 0,
                    last_created_at: None,
                    last_duration_ms: None,
                    last_error: None,
                },
            };
        }

        let singletons = lock(&self.singletons);
        let Some(cell) = singletons.get(&definition.name) else {
            return RuntimeState::NotCreated;
        };
        let state = lock(&cell.state);
        match &*state {
            CellState::Idle => RuntimeState::NotCreated,
            CellState::Creating(_) => RuntimeState::Creating,
            CellState::Created(created) => RuntimeState::Created {
                created_at: created.created_at,
                duration_ms: created.duration_ms,
            },
            CellState::Failed(message) => RuntimeState::Failed(message.clone()),
        }
    }

    pub(crate) fn resolution_count(&self, name: &str) -> u64 {
        let singletons = lock(&self.singletons);
        singletons
            .get(name)
            .map(|cell| cell.resolutions.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub(crate) fn advice_for_inspection(&self) -> Vec<(String, crate::bean::AdviceInfo)> {
        let mut advices = Vec::new();
        for definition in &self.definitions {
            for advice in &definition.advices {
                advices.push((definition.name.clone(), advice.clone()));
            }
        }
        advices
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct CreationGuard;

impl CreationGuard {
    fn enter(name: &str) -> SpringResult<Self> {
        CREATION_STACK.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(position) = stack.iter().position(|current| current == name) {
                let mut path: Vec<String> = stack[position..].to_vec();
                path.push(name.to_string());
                return Err(SpringError::CircularDependency {
                    path: path.join(" -> "),
                });
            }
            stack.push(name.to_string());
            Ok(Self)
        })
    }
}

impl Drop for CreationGuard {
    fn drop(&mut self) {
        CREATION_STACK.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

fn current_creation_path(name: &str) -> String {
    CREATION_STACK.with(|stack| {
        let stack = stack.borrow();
        if let Some(position) = stack.iter().position(|current| current == name) {
            let mut path = stack[position..].to_vec();
            path.push(name.to_string());
            path.join(" -> ")
        } else {
            format!("{name} -> {name}")
        }
    })
}

struct BeanCell {
    state: Mutex<CellState>,
    condition: Condvar,
    resolutions: AtomicU64,
}

impl BeanCell {
    fn new() -> Self {
        Self {
            state: Mutex::new(CellState::Idle),
            condition: Condvar::new(),
            resolutions: AtomicU64::new(0),
        }
    }
}

enum CellState {
    Idle,
    Creating(ThreadId),
    Created(CreatedBean),
    Failed(String),
}

struct CreatedBean {
    instance: BeanInstance,
    created_at: u64,
    duration_ms: f64,
}

#[derive(Default)]
struct PrototypeStats {
    created: u64,
    failed: u64,
    last_created_at: Option<u64>,
    last_duration_ms: Option<f64>,
    last_error: Option<String>,
}

/// A definition removed during the resolution phase.
#[derive(Clone, Debug)]
pub struct SkippedDefinition {
    pub name: String,
    pub type_name: String,
    pub condition: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub(crate) enum RuntimeState {
    NotCreated,
    Creating,
    Created {
        created_at: u64,
        duration_ms: f64,
    },
    Failed(String),
    Prototype {
        created: u64,
        failed: u64,
        last_created_at: Option<u64>,
        last_duration_ms: Option<f64>,
        last_error: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bean::BeanRole;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn definition<F>(name: &str, factory: F) -> BeanDefinition
    where
        F: Fn(&Container) -> SpringResult<BeanInstance> + Send + Sync + 'static,
    {
        BeanDefinition::builder(name)
            .type_name(name)
            .factory(factory)
            .build()
    }

    #[derive(Debug, PartialEq)]
    struct Greeter(String);

    #[test]
    fn creates_singletons_once_and_counts_resolutions() {
        let created = Arc::new(AtomicUsize::new(0));
        let created_for_factory = created.clone();
        let def = definition("greeter", move |_| {
            created_for_factory.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(Arc::new(Greeter("hi".to_string())))
        });
        let container = Container::new(Config::empty(), vec![def]).unwrap();

        let first = container.require::<Greeter>("greeter").unwrap();
        let second = container.require::<Greeter>("greeter").unwrap();
        assert_eq!(created.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(first.0, "hi");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(container.resolution_count("greeter"), 2);
    }

    #[test]
    fn resolves_dependencies_through_generated_factories() {
        let dep = definition("dep", |_| Ok(Arc::new(Greeter("dep".to_string()))));
        let consumer = BeanDefinition::builder("consumer")
            .type_name("Consumer")
            .dependencies(["dep"])
            .factory(|ctx| {
                let dep = ctx.require::<Greeter>("dep")?;
                Ok(Arc::new(dep.0.clone()))
            })
            .build();
        let container = Container::new(Config::empty(), vec![dep, consumer]).unwrap();
        let value = container.require::<String>("consumer").unwrap();
        assert_eq!(value.as_str(), "dep");
    }

    #[test]
    fn reports_circular_dependencies_with_path() {
        let a = BeanDefinition::builder("a")
            .dependencies(["b"])
            .factory(|ctx| {
                ctx.get("b")?;
                Ok(Arc::new(1u8))
            })
            .build();
        let b = BeanDefinition::builder("b")
            .dependencies(["a"])
            .factory(|ctx| {
                ctx.get("a")?;
                Ok(Arc::new(2u8))
            })
            .build();
        let container = Container::new(Config::empty(), vec![a, b]).unwrap();
        let error = container.get("a").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("circular"), "{message}");
        assert!(message.contains("a -> b -> a"), "{message}");
    }

    #[test]
    fn caches_failures_until_refreshed() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_in_factory = attempts.clone();
        let definition = BeanDefinition::builder("flaky")
            .factory(move |_| {
                let attempt = attempts_in_factory.fetch_add(1, AtomicOrdering::SeqCst);
                if attempt == 0 {
                    Err(SpringError::Other {
                        message: "boom".to_string(),
                    })
                } else {
                    Ok(Arc::new(42u32))
                }
            })
            .build();
        let container = Container::new(Config::empty(), vec![definition]).unwrap();
        assert!(container.get("flaky").is_err());
        assert!(container.get("flaky").is_err());
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 1);

        let value = container.refresh_bean("flaky").unwrap();
        assert_eq!(*value.downcast::<u32>().unwrap(), 42);
        assert_eq!(attempts.load(AtomicOrdering::SeqCst), 2);
    }

    #[test]
    fn prototypes_are_created_every_time() {
        let created = Arc::new(AtomicUsize::new(0));
        let created_in_factory = created.clone();
        let definition = BeanDefinition::builder("proto")
            .scope(Scope::Prototype)
            .factory(move |_| {
                created_in_factory.fetch_add(1, AtomicOrdering::SeqCst);
                Ok(Arc::new(1u8))
            })
            .build();
        let container = Container::new(Config::empty(), vec![definition]).unwrap();
        container.get("proto").unwrap();
        container.get("proto").unwrap();
        assert_eq!(created.load(AtomicOrdering::SeqCst), 2);
    }

    #[test]
    fn eager_refresh_skips_lazy_beans() {
        let lazy = BeanDefinition::builder("lazy")
            .lazy(true)
            .factory(|_| Ok(Arc::new(1u8)))
            .build();
        let container = Container::new(Config::empty(), vec![lazy]).unwrap();
        container.refresh().unwrap();
        assert!(matches!(
            container.runtime_state(&container.definition("lazy").unwrap()),
            RuntimeState::NotCreated
        ));
        container.instantiate("lazy").unwrap();
        assert!(matches!(
            container.runtime_state(&container.definition("lazy").unwrap()),
            RuntimeState::Created { .. }
        ));
    }

    #[test]
    fn rejects_missing_dependency_definitions() {
        let bad = BeanDefinition::builder("bad")
            .dependencies(["ghost"])
            .factory(|_| Ok(Arc::new(1u8)))
            .build();
        let error = Container::new(Config::empty(), vec![bad]).err().unwrap();
        assert!(error.to_string().contains("ghost"), "{error}");
    }

    #[test]
    fn get_by_type_respects_primary() {
        let first = BeanDefinition::builder("first")
            .type_id(TypeId::of::<Greeter>())
            .factory(|_| Ok(Arc::new(Greeter("first".to_string()))))
            .build();
        let second = BeanDefinition::builder("second")
            .type_id(TypeId::of::<Greeter>())
            .primary(true)
            .factory(|_| Ok(Arc::new(Greeter("second".to_string()))))
            .build();
        let container = Container::new(Config::empty(), vec![first, second]).unwrap();
        assert_eq!(container.get_by_type::<Greeter>().unwrap().0, "second");
    }

    #[test]
    fn waits_for_parallel_singleton_creation() {
        let slow = Arc::new(AtomicUsize::new(0));
        let slow_clone = slow.clone();
        let definition = BeanDefinition::builder("slow")
            .factory(move |_| {
                slow_clone.fetch_add(1, AtomicOrdering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
                Ok(Arc::new(Greeter("slow".to_string())))
            })
            .build();
        let container = Arc::new(Container::new(Config::empty(), vec![definition]).unwrap());
        let mut handles = Vec::new();
        for _ in 0..4 {
            let container = container.clone();
            handles.push(std::thread::spawn(move || {
                container.require::<Greeter>("slow").unwrap().0.clone()
            }));
        }
        for handle in handles {
            assert_eq!(handle.join().unwrap(), "slow");
        }
        assert_eq!(slow.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn aspect_advice_is_ordered_and_exposed() {
        // Sanity check that the role metadata used by the dashboard is intact.
        let definition = BeanDefinition::builder("aspect")
            .role(BeanRole::Aspect)
            .advices(vec![crate::bean::AdviceInfo {
                kind: "around".to_string(),
                method: "log".to_string(),
                pointcut: "*".to_string(),
                order: 0,
                is_async: false,
            }])
            .factory(|_| Ok(Arc::new(1u8)))
            .build();
        let container = Container::new(Config::empty(), vec![definition]).unwrap();
        assert_eq!(container.advice_for_inspection().len(), 1);
        assert_eq!(container.advice_for_inspection()[0].0, "aspect");
    }
}
