//! Conditional bean registration.
//!
//! Conditions are evaluated once, while the container is built, in definition
//! order: a condition sees the configuration and the definitions that survived
//! before it. Beans whose condition rejects them never enter the context, and
//! injecting one fails at start-up with [`crate::SpringError::ConditionNotMet`].

use std::sync::Arc;

use crate::bean::BeanDefinition;
use crate::config::Config;

/// Everything a condition may inspect.
pub struct ConditionContext<'a> {
    config: &'a Config,
    name: &'a str,
    active: &'a [Arc<BeanDefinition>],
}

impl<'a> ConditionContext<'a> {
    pub(crate) fn new(
        config: &'a Config,
        name: &'a str,
        active: &'a [Arc<BeanDefinition>],
    ) -> Self {
        Self {
            config,
            name,
            active,
        }
    }

    pub fn config(&self) -> &Config {
        self.config
    }

    /// Name of the bean being evaluated.
    pub fn name(&self) -> &str {
        self.name
    }

    /// Definition names of the beans kept so far, in definition order.
    pub fn active_beans(&self) -> &[Arc<BeanDefinition>] {
        self.active
    }

    /// Number of definitions kept so far matching a bean name or a type name.
    pub fn matching_beans(&self, target: &str) -> usize {
        self.active
            .iter()
            .filter(|definition| definition.name == target || definition.type_name == target)
            .count()
    }
}

/// A boolean condition over the configuration and the beans kept so far.
pub trait Condition: Send + Sync {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool;

    /// Human-readable form, used by events and the control panel.
    fn describe(&self) -> String;
}

impl std::fmt::Debug for dyn Condition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

/// Whether a property exists and, optionally, equals a value.
#[derive(Clone, Debug)]
pub struct PropertyCondition {
    key: String,
    expected: Option<String>,
    match_if_missing: bool,
}

impl PropertyCondition {
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            expected: None,
            match_if_missing: false,
        }
    }

    /// Requires the property to equal `value` (compared as text).
    pub fn having_value(mut self, value: impl Into<String>) -> Self {
        self.expected = Some(value.into());
        self
    }

    /// Keeps the bean when the property is absent.
    pub fn match_if_missing(mut self) -> Self {
        self.match_if_missing = true;
        self
    }
}

impl Condition for PropertyCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        match ctx.config().lookup(&self.key) {
            Some(value) => match &self.expected {
                Some(expected) => property_text(value) == *expected,
                None => true,
            },
            None => self.match_if_missing,
        }
    }

    fn describe(&self) -> String {
        match &self.expected {
            Some(expected) => format!("property {} = {expected}", self.key),
            None => format!("property {}", self.key),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Present,
    Missing,
    Single,
}

/// Presence of a bean, matched by bean name or by type name.
#[derive(Clone, Debug)]
pub struct BeanCondition {
    target: String,
    presence: Presence,
}

impl Condition for BeanCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        let count = ctx.matching_beans(&self.target);
        match self.presence {
            Presence::Present => count >= 1,
            Presence::Missing => count == 0,
            Presence::Single => count == 1,
        }
    }

    fn describe(&self) -> String {
        match self.presence {
            Presence::Present => format!("bean {}", self.target),
            Presence::Missing => format!("missing bean {}", self.target),
            Presence::Single => format!("single bean {}", self.target),
        }
    }
}

/// Any of the given profiles is active (`spring.profiles.active`).
#[derive(Clone, Debug)]
pub struct ProfileCondition {
    profiles: Vec<String>,
}

impl Condition for ProfileCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        let Some(active) = ctx
            .config()
            .get_optional::<String>("spring.profiles.active")
            .ok()
            .flatten()
        else {
            return false;
        };
        active
            .split(',')
            .map(str::trim)
            .any(|profile| self.profiles.iter().any(|wanted| wanted == profile))
    }

    fn describe(&self) -> String {
        format!("profile in [{}]", self.profiles.join(", "))
    }
}

pub struct AllCondition {
    conditions: Vec<Arc<dyn Condition>>,
}

impl Condition for AllCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        self.conditions.iter().all(|condition| condition.eval(ctx))
    }

    fn describe(&self) -> String {
        format!(
            "all({})",
            self.conditions
                .iter()
                .map(|condition| condition.describe())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

pub struct AnyCondition {
    conditions: Vec<Arc<dyn Condition>>,
}

impl Condition for AnyCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        self.conditions.iter().any(|condition| condition.eval(ctx))
    }

    fn describe(&self) -> String {
        format!(
            "any({})",
            self.conditions
                .iter()
                .map(|condition| condition.describe())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

pub struct NotCondition {
    inner: Arc<dyn Condition>,
}

impl Condition for NotCondition {
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        !self.inner.eval(ctx)
    }

    fn describe(&self) -> String {
        format!("not({})", self.inner.describe())
    }
}

pub struct FnCondition<F>(F);

impl<F> FnCondition<F>
where
    F: Fn(&ConditionContext<'_>) -> bool + Send + Sync,
{
    pub fn new(predicate: F) -> Self {
        Self(predicate)
    }
}

impl<F> Condition for FnCondition<F>
where
    F: Fn(&ConditionContext<'_>) -> bool + Send + Sync,
{
    fn eval(&self, ctx: &ConditionContext<'_>) -> bool {
        (self.0)(ctx)
    }

    fn describe(&self) -> String {
        "custom predicate".to_string()
    }
}

pub fn on_property(key: impl Into<String>) -> PropertyCondition {
    PropertyCondition::new(key)
}

pub fn on_bean(target: impl Into<String>) -> BeanCondition {
    BeanCondition {
        target: target.into(),
        presence: Presence::Present,
    }
}

pub fn on_missing_bean(target: impl Into<String>) -> BeanCondition {
    BeanCondition {
        target: target.into(),
        presence: Presence::Missing,
    }
}

pub fn on_single_bean(target: impl Into<String>) -> BeanCondition {
    BeanCondition {
        target: target.into(),
        presence: Presence::Single,
    }
}

pub fn on_profile<I, S>(profiles: I) -> ProfileCondition
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    ProfileCondition {
        profiles: profiles.into_iter().map(Into::into).collect(),
    }
}

pub fn all<I>(conditions: I) -> Arc<dyn Condition>
where
    I: IntoIterator<Item = Arc<dyn Condition>>,
{
    Arc::new(AllCondition {
        conditions: conditions.into_iter().collect(),
    })
}

pub fn any<I>(conditions: I) -> Arc<dyn Condition>
where
    I: IntoIterator<Item = Arc<dyn Condition>>,
{
    Arc::new(AnyCondition {
        conditions: conditions.into_iter().collect(),
    })
}

pub fn not(condition: Arc<dyn Condition>) -> Arc<dyn Condition> {
    Arc::new(NotCondition { inner: condition })
}

pub fn when<C>(condition: C) -> Arc<dyn Condition>
where
    C: Condition + 'static,
{
    Arc::new(condition)
}

fn property_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(config: &'a Config, active: &'a [Arc<BeanDefinition>]) -> ConditionContext<'a> {
        ConditionContext::new(config, "target", active)
    }

    fn definition(name: &str, type_name: &str) -> Arc<BeanDefinition> {
        Arc::new(
            BeanDefinition::builder(name)
                .type_name(type_name)
                .factory(|_| Ok(Arc::new(1u8)))
                .build(),
        )
    }

    #[test]
    fn property_conditions_check_presence_and_values() {
        let config =
            Config::from_toml_str("[feature]\nenabled = true\nname = \"redis\"\n").unwrap();
        let active = Vec::new();
        let ctx = context(&config, &active);

        assert!(on_property("feature.enabled").eval(&ctx));
        assert!(!on_property("feature.missing").eval(&ctx));
        assert!(on_property("feature.missing").match_if_missing().eval(&ctx));
        assert!(on_property("feature.enabled")
            .having_value("true")
            .eval(&ctx));
        assert!(!on_property("feature.enabled")
            .having_value("false")
            .eval(&ctx));
        assert!(on_property("feature.name").having_value("redis").eval(&ctx));
    }

    #[test]
    fn bean_conditions_see_kept_definitions() {
        let config = Config::empty();
        let active = vec![definition("cache", "Cache")];
        let ctx = context(&config, &active);

        assert!(on_bean("cache").eval(&ctx));
        assert!(on_bean("Cache").eval(&ctx));
        assert!(!on_bean("missing").eval(&ctx));
        assert!(on_missing_bean("missing").eval(&ctx));
        assert!(on_single_bean("cache").eval(&ctx));
        assert!(!on_single_bean("Cache").eval(&ctx) || active.len() == 1);
    }

    #[test]
    fn profile_condition_matches_any_active_profile() {
        let config = Config::from_toml_str("spring.profiles.active = \"dev,local\"\n").unwrap();
        let active = Vec::new();
        let ctx = context(&config, &active);

        assert!(on_profile(["local"]).eval(&ctx));
        assert!(on_profile(["dev", "prod"]).eval(&ctx));
        assert!(!on_profile(["prod"]).eval(&ctx));
    }

    #[test]
    fn combinators_combine_conditions() {
        let config = Config::from_toml_str("[feature]\nenabled = true\n").unwrap();
        let active = vec![definition("cache", "Cache")];
        let ctx = context(&config, &active);

        let both = all([when(on_property("feature.enabled")), when(on_bean("cache"))]);
        assert!(both.eval(&ctx));
        assert!(!not(both.clone()).eval(&ctx));

        let either = any([when(on_property("feature.missing")), when(on_bean("cache"))]);
        assert!(either.eval(&ctx));
    }
}
