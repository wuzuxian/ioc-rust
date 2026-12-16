use spring::prelude::*;

use greeting_lib::GreetingRepository;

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
