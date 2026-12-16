mod beans;
mod generated;

use spring::prelude::*;
use spring_web::prelude::*;

fn main() -> SpringResult<()> {
    let mut app = SpringApplication::builder()
        .config_file("application.toml")
        .definitions(generated::definitions())
        .run_async()?;

    let ctx = app.context().clone();
    let controller = generated::get_user_controller(&ctx)?;
    let created = controller.create_user(
        Request::new(HttpMethod::Post, "/users")
            .with_body(br#"{"id": 0, "name": "demo", "email": null}"#.to_vec()),
    )?;
    println!("bootstrap POST /users -> {}", created.status);

    println!("web server: Ctrl-C to stop");
    app.wait_for_shutdown();
    app.shutdown();
    Ok(())
}
