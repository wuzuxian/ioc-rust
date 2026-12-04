mod beans;
mod generated;

use beans::GreetingService;
use spring::prelude::*;

fn main() -> SpringResult<()> {
    SpringApplication::builder()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .dashboard_from_config()
        .run(|ctx| {
            let service = generated::get_greeting_service(ctx)?;
            println!("{}", service.greet("Hello")?);

            let settings = generated::get_app_settings(ctx)?;
            println!(
                "application: {} v{} — {}",
                settings.name, settings.version, settings.greeting
            );

            let announcer = generated::get_greeting_announcer(ctx)?;
            println!("{}", announcer.announce());

            let first = generated::get_request_id(ctx)?;
            let second = generated::get_request_id(ctx)?;
            println!(
                "prototype request ids: {} and {}",
                first.prefix, second.prefix
            );
            println!("dashboard: open http://127.0.0.1:8090 (Ctrl-C to stop)");
            Ok(())
        })
}
