use std::any::{Any, TypeId};
use std::fmt;
use std::sync::Arc;

use serde::Serialize;

use crate::condition::Condition;
use crate::lifecycle::{Runner, Server};
use crate::{Container, SpringResult};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Singleton,
    Prototype,
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Singleton => f.write_str("singleton"),
            Self::Prototype => f.write_str("prototype"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BeanRole {
    #[default]
    Component,
    Service,
    Repository,
    Controller,
    Configuration,
    Aspect,
}

impl BeanRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Component => "component",
            Self::Service => "service",
            Self::Repository => "repository",
            Self::Controller => "controller",
            Self::Configuration => "configuration",
            Self::Aspect => "aspect",
        }
    }
}

/// Dashboard-facing description of one advice method discovered by the CLI.
#[derive(Clone, Debug, Serialize)]
pub struct AdviceInfo {
    pub kind: String,
    pub method: String,
    pub pointcut: String,
    pub order: i32,
    /// Async advices run on the async advice chain (`AsyncAdviceChain`);
    /// sync advices run on the sync chain. Since M9 the two chains are not
    /// bridged, so consumers need this to tell them apart.
    pub is_async: bool,
}

/// Dashboard-facing record of one resolved injection point: same shape as the
/// generator's `WiringDecision`, carried on the [`BeanDefinition`] so the
/// runtime can answer "why was this bean wired this way" without replaying
/// start-up. Emitted by `cargo spring generate`.
#[derive(Clone, Debug, Serialize)]
pub struct WiringInfo {
    /// Bean that owns the injection site.
    pub owner: String,
    /// Field or constructor label, e.g. `repo` or `new.repo`.
    pub site: String,
    /// Requested type as written at the injection point.
    pub requested: String,
    /// Every candidate considered, sorted by name.
    pub candidates: Vec<String>,
    /// What was actually chosen (bean names, in order).
    pub selected: Vec<String>,
    /// Why `selected` won: `only candidate`, `primary candidate`,
    /// `explicit bean name`, `explicit order tag`, `bean-name order`, …
    pub reason: String,
}

pub type BeanInstance = Arc<dyn Any + Send + Sync>;
pub type BeanFactory = Arc<dyn Fn(&Container) -> SpringResult<BeanInstance> + Send + Sync>;
/// Calls the bean's `#[pre_destroy]` method on the instance published under its
/// effective type (proxy or concrete).
pub type DestroyHook = Arc<dyn Fn(&BeanInstance) -> SpringResult<()> + Send + Sync>;
pub type RunnerHook = Arc<dyn Fn(&BeanInstance) -> Option<Arc<dyn Runner>> + Send + Sync>;
pub type ServerHook = Arc<dyn Fn(&BeanInstance) -> Option<Arc<dyn Server>> + Send + Sync>;

/// Everything the runtime knows about a bean. The factory is generated Rust
/// code; there is no runtime reflection.
#[derive(Clone)]
pub struct BeanDefinition {
    pub name: String,
    pub type_name: String,
    pub effective_type_name: String,
    pub role: BeanRole,
    pub scope: Scope,
    pub lazy: bool,
    pub primary: bool,
    pub dependencies: Vec<String>,
    pub config_keys: Vec<String>,
    pub aspects: Vec<String>,
    pub advices: Vec<AdviceInfo>,
    /// Resolved injection decisions for this bean's sites, produced by the
    /// generator and surfaced through the dashboard and `created` events.
    pub wiring: Vec<WiringInfo>,
    pub source: String,
    pub order: i32,
    pub type_id: Option<TypeId>,
    /// Registration condition, evaluated once while the container is built.
    pub condition: Option<Arc<dyn Condition>>,
    factory: Option<BeanFactory>,
    destroy: Option<DestroyHook>,
    runner: Option<RunnerHook>,
    server: Option<ServerHook>,
}

impl fmt::Debug for BeanDefinition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeanDefinition")
            .field("name", &self.name)
            .field("type_name", &self.type_name)
            .field("effective_type_name", &self.effective_type_name)
            .field("scope", &self.scope)
            .field("dependencies", &self.dependencies)
            .finish_non_exhaustive()
    }
}

impl BeanDefinition {
    pub fn builder(name: impl Into<String>) -> BeanDefinitionBuilder {
        BeanDefinitionBuilder::new(name)
    }

    pub(crate) fn create(&self, ctx: &Container) -> SpringResult<BeanInstance> {
        match &self.factory {
            Some(factory) => factory(ctx),
            None => Err(crate::SpringError::invalid_definition(format!(
                "bean `{}` has no generated factory",
                self.name
            ))),
        }
    }

    pub(crate) fn has_factory(&self) -> bool {
        self.factory.is_some()
    }

    pub fn is_proxied(&self) -> bool {
        self.effective_type_name != self.type_name
    }

    pub(crate) fn destroy_hook(&self) -> Option<DestroyHook> {
        self.destroy.clone()
    }

    pub(crate) fn runner_hook(&self) -> Option<RunnerHook> {
        self.runner.clone()
    }

    pub(crate) fn server_hook(&self) -> Option<ServerHook> {
        self.server.clone()
    }

    pub fn has_destroy(&self) -> bool {
        self.destroy.is_some()
    }

    pub fn is_runner(&self) -> bool {
        self.runner.is_some()
    }

    pub fn is_server(&self) -> bool {
        self.server.is_some()
    }
}

pub struct BeanDefinitionBuilder {
    name: String,
    type_name: Option<String>,
    effective_type_name: Option<String>,
    role: BeanRole,
    scope: Scope,
    lazy: bool,
    primary: bool,
    dependencies: Vec<String>,
    config_keys: Vec<String>,
    aspects: Vec<String>,
    advices: Vec<AdviceInfo>,
    wiring: Vec<WiringInfo>,
    source: String,
    order: i32,
    type_id: Option<TypeId>,
    condition: Option<Arc<dyn Condition>>,
    factory: Option<BeanFactory>,
    destroy: Option<DestroyHook>,
    runner: Option<RunnerHook>,
    server: Option<ServerHook>,
}

impl BeanDefinitionBuilder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_name: None,
            effective_type_name: None,
            role: BeanRole::Component,
            scope: Scope::Singleton,
            lazy: false,
            primary: false,
            dependencies: Vec::new(),
            config_keys: Vec::new(),
            aspects: Vec::new(),
            advices: Vec::new(),
            wiring: Vec::new(),
            source: String::new(),
            order: 0,
            type_id: None,
            condition: None,
            factory: None,
            destroy: None,
            runner: None,
            server: None,
        }
    }

    pub fn type_name(mut self, type_name: impl Into<String>) -> Self {
        self.type_name = Some(type_name.into());
        self
    }

    pub fn effective_type_name(mut self, type_name: impl Into<String>) -> Self {
        self.effective_type_name = Some(type_name.into());
        self
    }

    pub fn role(mut self, role: BeanRole) -> Self {
        self.role = role;
        self
    }

    pub fn scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    pub fn lazy(mut self, lazy: bool) -> Self {
        self.lazy = lazy;
        self
    }

    pub fn primary(mut self, primary: bool) -> Self {
        self.primary = primary;
        self
    }

    pub fn dependencies<I, S>(mut self, dependencies: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.dependencies = dependencies.into_iter().map(Into::into).collect();
        self
    }

    pub fn config_keys<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config_keys = keys.into_iter().map(Into::into).collect();
        self
    }

    pub fn aspects<I, S>(mut self, aspects: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aspects = aspects.into_iter().map(Into::into).collect();
        self
    }

    pub fn advices(mut self, advices: Vec<AdviceInfo>) -> Self {
        self.advices = advices;
        self
    }

    /// Records the resolved injection decisions for this bean's sites.
    pub fn wiring(mut self, wiring: Vec<WiringInfo>) -> Self {
        self.wiring = wiring;
        self
    }

    pub fn source(mut self, file: &str, line: u32) -> Self {
        self.source = format!("{file}:{line}");
        self
    }

    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }

    pub fn type_id(mut self, type_id: TypeId) -> Self {
        self.type_id = Some(type_id);
        self
    }

    /// Registers a condition; the bean is dropped during resolution when it
    /// evaluates to `false`.
    pub fn when<C>(mut self, condition: C) -> Self
    where
        C: Condition + 'static,
    {
        self.condition = Some(Arc::new(condition));
        self
    }

    pub fn when_shared(mut self, condition: Arc<dyn Condition>) -> Self {
        self.condition = Some(condition);
        self
    }

    pub fn factory<F>(mut self, factory: F) -> Self
    where
        F: Fn(&Container) -> SpringResult<BeanInstance> + Send + Sync + 'static,
    {
        self.factory = Some(Arc::new(factory));
        self
    }

    pub fn destroy<F>(mut self, destroy: F) -> Self
    where
        F: Fn(&BeanInstance) -> SpringResult<()> + Send + Sync + 'static,
    {
        self.destroy = Some(Arc::new(destroy));
        self
    }

    pub fn runner<F>(mut self, runner: F) -> Self
    where
        F: Fn(&BeanInstance) -> Option<Arc<dyn Runner>> + Send + Sync + 'static,
    {
        self.runner = Some(Arc::new(runner));
        self
    }

    pub fn server<F>(mut self, server: F) -> Self
    where
        F: Fn(&BeanInstance) -> Option<Arc<dyn Server>> + Send + Sync + 'static,
    {
        self.server = Some(Arc::new(server));
        self
    }

    pub fn build(self) -> BeanDefinition {
        let type_name = self.type_name.unwrap_or_else(|| self.name.clone());
        let effective_type_name = self
            .effective_type_name
            .clone()
            .unwrap_or_else(|| type_name.clone());
        BeanDefinition {
            name: self.name,
            type_name,
            effective_type_name,
            role: self.role,
            scope: self.scope,
            lazy: self.lazy,
            primary: self.primary,
            dependencies: self.dependencies,
            config_keys: self.config_keys,
            aspects: self.aspects,
            advices: self.advices,
            wiring: self.wiring,
            source: self.source,
            order: self.order,
            type_id: self.type_id,
            condition: self.condition,
            factory: self.factory,
            destroy: self.destroy,
            runner: self.runner,
            server: self.server,
        }
    }
}
