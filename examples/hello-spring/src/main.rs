mod beans;
mod generated;

use beans::GreetingService;
use spring::prelude::*;

fn main() -> SpringResult<()> {
    // Start-up runs to completion here: beans, then runners, then servers.
    // `logging_from_env()` installs the RUST_LOG-driven `tracing` subscriber
    // before anything runs, so container start-up itself is logged.
    let mut app = SpringApplication::builder()
        .logging_from_env()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run_async()?;

    let ctx = app.context().clone();
    let service = generated::get_greeting_service(&ctx)?;
    println!("{}", service.greet("Hello")?);

    let settings = generated::get_app_settings(&ctx)?;
    println!(
        "application: {} v{} — {}",
        settings.name, settings.version, settings.greeting
    );

    let announcer = generated::get_greeting_announcer(&ctx)?;
    println!("{}", announcer.announce());

    // The library bean is advised by the application aspect: the accessor
    // hands out the app-side wrap proxy and the message comes back rewritten.
    let repository = generated::get_in_memory_greeting_repository(&ctx)?;
    println!("cross-crate message: {}", repository.find_message("M11")?);
    let farewell = generated::get_in_memory_farewell_repository(&ctx)?;
    println!("cross-crate farewell: {}", farewell.farewell("M11")?);

    let pipeline = generated::get_greeting_pipeline(&ctx)?;
    println!("pipeline order: {:?}", pipeline.order());
    println!("pipeline output: {}", pipeline.run("  hello pipeline  "));

    let retry = generated::get_retry_policy(&ctx)?;
    println!(
        "retry policy: {} attempts, {}ms delay",
        retry.attempts, retry.delay_ms
    );

    let reporter = generated::get_pool_reporter(&ctx)?;
    println!("{}", reporter.describe());

    let banner = generated::get_dev_banner(&ctx)?;
    println!("{}", banner.message());
    let skipped: Vec<String> = ctx
        .skipped()
        .iter()
        .map(|skipped| skipped.name.clone())
        .collect();
    println!("skipped beans: {skipped:?}");

    let first = generated::get_request_id(&ctx)?;
    let second = generated::get_request_id(&ctx)?;
    println!(
        "prototype request ids: {} and {}",
        first.prefix, second.prefix
    );

    match app.dashboard_url() {
        Some(url) => println!("dashboard: open {url} (Ctrl-C to stop)"),
        None => println!("dashboard: disabled (Ctrl-C to stop)"),
    }

    app.wait_for_shutdown();
    app.shutdown();
    Ok(())
}
