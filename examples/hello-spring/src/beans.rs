use spring::prelude::*;

use greeting_lib::{FarewellRepository, GreetingRepository};

pub trait GreetingService: Send + Sync {
    fn greet(&self, greeting: &str) -> SpringResult<String>;
}

#[service(name = "greetingService")]
pub struct GreetingServiceImpl {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,
    #[value("greeting.prefix", default = "dear")]
    pub(crate) prefix: String,
    #[value("greeting.punctuation", default = "!")]
    pub(crate) punctuation: String,
}

impl GreetingServiceImpl {
    #[post_construct]
    pub(crate) fn warm_up(&self) {
        println!(
            "[greeting] service ready: {} <name>{}",
            self.prefix, self.punctuation
        );
    }

    #[pre_destroy]
    pub(crate) fn shutdown(&self) {
        println!("[greeting] service destroyed");
    }
}

impl GreetingService for GreetingServiceImpl {
    fn greet(&self, greeting: &str) -> SpringResult<String> {
        Ok(format!(
            "{greeting}, {} {}{}",
            self.prefix,
            self.repository.find_name(),
            self.punctuation
        ))
    }
}

#[service]
pub struct GreetingAnnouncer {
    repository: Arc<dyn GreetingRepository>,
}

impl GreetingAnnouncer {
    #[autowired]
    pub(crate) fn new(repository: Arc<dyn GreetingRepository>) -> Self {
        Self { repository }
    }

    pub fn announce(&self) -> String {
        format!("announcer sees {}", self.repository.find_name())
    }
}

#[service(scope = "prototype", name = "requestId")]
pub struct RequestId {
    #[value("request.prefix", default = "req")]
    pub(crate) prefix: String,
}

#[configuration]
#[config_properties(prefix = "app")]
#[derive(Debug, serde::Deserialize)]
pub struct AppSettings {
    pub name: String,
    pub version: String,
    pub greeting: String,
}

#[service]
pub struct AuditLog {
    #[value("audit.enabled", default = true)]
    pub(crate) enabled: bool,
}

impl AuditLog {
    pub fn record(&self, message: &str) {
        if self.enabled {
            println!("[audit] {message}");
        }
    }
}

#[aspect(order = 10)]
pub struct LoggingAspect {
    #[inject]
    pub(crate) audit: Arc<AuditLog>,
}

impl LoggingAspect {
    #[before("GreetingService.greet", order = 5)]
    pub(crate) fn before_greet(&self, join_point: &JoinPoint) {
        self.audit.record(&format!(
            "before {} args={}",
            join_point.signature(),
            join_point.args_preview()
        ));
    }

    #[around("GreetingService.greet")]
    pub(crate) fn around_greet(
        &self,
        proceeding: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        let started = std::time::Instant::now();
        let result = proceeding.proceed()?;
        let preview = result
            .downcast_ref::<SpringResult<String>>()
            .and_then(|result| result.as_ref().ok())
            .cloned()
            .unwrap_or_else(|| "<error>".to_string());
        self.audit.record(&format!(
            "around {} took {:?}: {preview}",
            proceeding.join_point().signature(),
            started.elapsed()
        ));
        Ok(result)
    }
}

/// Application-side aspect weaving into beans exported by `greeting-lib`.
/// The generated `AppProxy` chains these advices outside the library's own
/// proxy, so application notifications wrap library notifications.
#[aspect(order = 20)]
pub struct CrossCrateAspect;

impl CrossCrateAspect {
    #[before("GreetingRepository.find_message", order = 5)]
    pub(crate) fn before(&self, join_point: &JoinPoint) {
        println!("[cross-crate before] {}", join_point.signature());
    }

    #[around("GreetingRepository.find_message")]
    pub(crate) fn around_message(
        &self,
        proceeding: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        let result = proceeding.proceed()?;
        let rewritten = match result.downcast::<SpringResult<String>>() {
            Ok(value) => Box::new((*value).map(|message| message.to_uppercase()))
                as Box<dyn std::any::Any + Send + Sync>,
            Err(result) => result,
        };
        Ok(rewritten)
    }

    #[around("FarewellRepository.farewell")]
    pub(crate) fn around_farewell(
        &self,
        proceeding: &ProceedingJoinPoint<'_>,
    ) -> SpringResult<Box<dyn std::any::Any + Send + Sync>> {
        println!("[cross-crate around] advising a conditional library bean");
        proceeding.proceed()
    }
}

/// Runner asserting the cross-crate advices actually rewrote the library
/// call: the application `around` uppercases the message (outer chain) while
/// the library answers underneath, and the condition-gated farewell bean is
/// woven like a local one.
#[service]
pub struct CrossCrateCheck {
    #[inject]
    pub(crate) repository: Arc<dyn GreetingRepository>,
    #[inject]
    pub(crate) farewell: Arc<dyn FarewellRepository>,
}

impl Runner for CrossCrateCheck {
    fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
        let message = self.repository.find_message("M11")?;
        assert_eq!(
            message, "WELCOME, M11! GREETINGS FROM RUSTACEAN.",
            "cross-crate around advice should rewrite the message"
        );
        println!("[runner] cross-crate advice rewrote the message: {message}");
        let farewell = self.farewell.farewell("M11")?;
        println!("[runner] conditional library bean answered: {farewell}");
        Ok(())
    }
}

#[service]
pub struct StartupTasks;

impl Runner for StartupTasks {
    fn run(&self, ctx: &AppContext) -> SpringResult<()> {
        println!(
            "[runner] startup tasks completed (context uptime {}ms)",
            ctx.uptime_ms()
        );
        Ok(())
    }
}

#[service]
pub struct Heartbeat;

impl Server for Heartbeat {
    fn run(&self, ctx: AppContext, ready: ReadySignal) -> SpringResult<()> {
        println!("[server] heartbeat listening");
        ready.trigger_and_wait();

        let mut ticks = 0u32;
        while !ctx.wait_timeout(std::time::Duration::from_secs(2)) {
            ticks += 1;
            println!("[server] heartbeat tick {ticks}");
        }
        println!("[server] heartbeat stopped after {ticks} ticks");
        Ok(())
    }

    fn stop(&self) -> SpringResult<()> {
        Ok(())
    }
}

pub trait GreetingFilter: Send + Sync {
    fn label(&self) -> String;
    fn apply(&self, message: String) -> String;
}

#[service(name = "trimFilter")]
pub struct TrimFilter;

impl GreetingFilter for TrimFilter {
    fn label(&self) -> String {
        "trim".to_string()
    }

    fn apply(&self, message: String) -> String {
        message.trim().to_string()
    }
}

#[service(name = "markFilter")]
pub struct MarkFilter;

impl GreetingFilter for MarkFilter {
    fn label(&self) -> String {
        "mark".to_string()
    }

    fn apply(&self, message: String) -> String {
        format!(">{message}<")
    }
}

#[service(name = "counterFilter")]
pub struct CounterFilter;

impl GreetingFilter for CounterFilter {
    fn label(&self) -> String {
        "counter".to_string()
    }

    fn apply(&self, message: String) -> String {
        message
    }
}

/// Collects every `GreetingFilter`; `*` picks up the rest in bean-name order.
#[service]
pub struct GreetingPipeline {
    #[inject(beans = "trimFilter,*,markFilter")]
    pub(crate) filters: Vec<Arc<dyn GreetingFilter>>,
}

impl GreetingPipeline {
    pub fn run(&self, message: &str) -> String {
        self.filters
            .iter()
            .fold(message.to_string(), |current, filter| filter.apply(current))
    }

    pub fn order(&self) -> Vec<String> {
        self.filters.iter().map(|filter| filter.label()).collect()
    }
}

#[service]
pub struct RetryPolicy {
    pub(crate) attempts: u32,
    pub(crate) delay_ms: u64,
}

impl RetryPolicy {
    /// Configuration values are bound to named constructor parameters because
    /// Rust does not allow attribute macros on function arguments.
    #[autowired(
        value(attempts = "retry.attempts", default = 3),
        value(delay_ms = "retry.delay-ms", default = 250)
    )]
    pub(crate) fn new(attempts: u32, delay_ms: u64) -> Self {
        Self { attempts, delay_ms }
    }
}

/// Third-party style type that the framework does not manage directly.
pub struct ConnectionPool {
    pub size: u32,
}

pub struct AuditSink;

#[configuration]
pub struct InfraConfig {
    #[value("infra.pool-size", default = 4)]
    pub(crate) pool_size: u32,
}

impl InfraConfig {
    /// `#[bean]` exports a child bean; the configuration bean is its parent.
    #[bean(primary)]
    pub(crate) fn connection_pool(&self) -> Arc<ConnectionPool> {
        Arc::new(ConnectionPool {
            size: self.pool_size,
        })
    }

    #[bean(name = "auditSink")]
    pub(crate) fn audit_sink(&self) -> SpringResult<Arc<AuditSink>> {
        Ok(Arc::new(AuditSink))
    }
}

#[service]
pub struct PoolReporter {
    #[inject]
    pub(crate) pool: Arc<ConnectionPool>,
    #[inject(bean = "auditSink")]
    pub(crate) sink: Arc<AuditSink>,
}

impl PoolReporter {
    pub fn describe(&self) -> String {
        let _ = &self.sink;
        format!("connection pool holds {} connections", self.pool.size)
    }
}

#[service]
#[conditional(profile = "dev")]
pub struct DevBanner;

impl DevBanner {
    pub fn message(&self) -> &'static str {
        "[dev] development profile active"
    }
}

/// Registered only in production; the dev profile drops it.
#[service]
#[conditional(profile = "prod")]
pub struct ProdGuard;

/// Mutual peers referencing each other only through `spring::Lazy<T>` slots:
/// a construction cycle the generator allows because every edge is lazy. The
/// slots fill at the end of refresh, so the runner below sees both peers.
pub trait RoundTable: Send + Sync {
    fn name_of(&self) -> &'static str;
}

#[service]
pub struct LazyKnight {
    // Read by no-one; the field exists to model the mutual reference.
    #[allow(dead_code)]
    #[inject(bean = "lazySquire")]
    pub(crate) peer: spring::Lazy<dyn RoundTable>,
}

impl RoundTable for LazyKnight {
    fn name_of(&self) -> &'static str {
        "knight"
    }
}

#[service]
pub struct LazySquire {
    // Read by no-one; the field exists to model the mutual reference.
    #[allow(dead_code)]
    #[inject(bean = "lazyKnight")]
    pub(crate) peer: spring::Lazy<dyn RoundTable>,
}

impl RoundTable for LazySquire {
    fn name_of(&self) -> &'static str {
        "squire"
    }
}

/// Verifies the lazy wiring at startup: once every bean exists the fill
/// phase resolves both slots, so the runner phase sees live peers.
#[service]
pub struct LazyWiringCheck {
    #[inject(bean = "lazyKnight")]
    pub(crate) knight: spring::Lazy<dyn RoundTable>,
    #[inject(bean = "lazySquire")]
    pub(crate) squire: spring::Lazy<dyn RoundTable>,
}

impl Runner for LazyWiringCheck {
    fn run(&self, _ctx: &AppContext) -> SpringResult<()> {
        let knight = self.knight.get().ok_or_else(|| SpringError::BeanState {
            name: "lazyKnight".to_string(),
            message: "lazy peer was not filled before the runner phase".to_string(),
        })?;
        let squire = self.squire.get().ok_or_else(|| SpringError::BeanState {
            name: "lazySquire".to_string(),
            message: "lazy peer was not filled before the runner phase".to_string(),
        })?;
        assert_eq!(knight.name_of(), "knight");
        assert_eq!(squire.name_of(), "squire");
        Ok(())
    }
}
