use std::fs;
use std::sync::Arc;

use spring_core::{BeanDefinition, BeanInstance, Config, SpringApplication};

#[test]
fn cli_arguments_override_files_and_env() {
    let config = Config::from_toml_str("[server]\nport = 1\n")
        .unwrap()
        .with_cli_args(["-Dserver.port=9", "-Ddebug", "--unknown-flag"]);

    assert_eq!(config.get::<u16>("server.port").unwrap(), 9);
    assert!(config.get::<bool>("debug").unwrap());
    assert!(config.sources().contains(&"command-line".to_string()));
}

#[test]
fn properties_files_load_and_type_values() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("app.properties");
    fs::write(
        &path,
        "# comment\nserver.port = 8081\napp.name = \"edge\"\nfeature.enabled: true\n",
    )
    .unwrap();

    let config = Config::load_file(&path).unwrap();
    assert_eq!(config.get::<u16>("server.port").unwrap(), 8081);
    assert_eq!(config.get::<String>("app.name").unwrap(), "edge");
    assert!(config.get::<bool>("feature.enabled").unwrap());
}

#[test]
fn json_files_load() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("app.json");
    fs::write(&path, r#"{"server":{"port":8082},"app":{"name":"json"}}"#).unwrap();

    let config = Config::load_file(&path).unwrap();
    assert_eq!(config.get::<u16>("server.port").unwrap(), 8082);
    assert_eq!(config.get::<String>("app.name").unwrap(), "json");
}

#[test]
fn config_dir_applies_profiles_in_declared_order() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "[server]\nport = 1\nname = \"base\"\n",
    )
    .unwrap();
    fs::write(dir.join("app-dev.toml"), "[server]\nname = \"dev\"\n").unwrap();
    fs::write(dir.join("app-local.toml"), "[server]\nname = \"local\"\n").unwrap();

    let config = Config::load_dir(dir, "app", &["dev".to_string(), "local".to_string()]).unwrap();
    assert_eq!(config.get::<u16>("server.port").unwrap(), 1);
    assert_eq!(config.get::<String>("server.name").unwrap(), "local");
}

#[test]
fn imported_files_are_merged() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "spring.config.import = [\"database.toml\"]\nenv = \"dev\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("database.toml"),
        "[database]\nurl = \"postgres://localhost\"\n",
    )
    .unwrap();

    let mut config = Config::load_file(dir.join("app.toml")).unwrap();
    config.apply_imports(dir).unwrap();

    assert_eq!(
        config.get::<String>("database.url").unwrap(),
        "postgres://localhost"
    );
    assert_eq!(config.get::<String>("env").unwrap(), "dev");
}

#[test]
fn missing_import_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "spring.config.import = [\"ghost.toml\"]\n",
    )
    .unwrap();

    let mut config = Config::load_file(dir.join("app.toml")).unwrap();
    let error = config.apply_imports(dir).unwrap_err();
    assert!(error.to_string().contains("ghost.toml"), "{error}");
}

#[test]
fn application_loads_a_config_directory_with_profiles() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(dir.join("app.toml"), "[server]\nport = 1\n").unwrap();
    fs::write(dir.join("app-test.toml"), "[server]\nport = 2\n").unwrap();

    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .profile("test")
        .build()
        .unwrap();

    assert_eq!(container.config().get::<u16>("server.port").unwrap(), 2);
}

#[test]
fn application_properties_stay_below_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("app.toml");
    fs::write(&path, "[server]\nport = 3\n").unwrap();

    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_file(&path)
        .property("server.port", "1")
        .property("server.host", "0.0.0.0")
        .build()
        .unwrap();

    assert_eq!(container.config().get::<u16>("server.port").unwrap(), 3);
    assert_eq!(
        container.config().get::<String>("server.host").unwrap(),
        "0.0.0.0"
    );
}

#[test]
fn profiles_active_in_config_drives_profile_files() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "spring.profiles.active = \"dev\"\n[server]\nname = \"base\"\n",
    )
    .unwrap();
    fs::write(dir.join("app-dev.toml"), "[server]\nname = \"dev\"\n").unwrap();

    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .build()
        .unwrap();

    assert_eq!(
        container.config().get::<String>("server.name").unwrap(),
        "dev"
    );
}

#[test]
fn profiles_active_from_imported_file_drives_profile_files() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "spring.config.import = [\"env.toml\"]\n[server]\nname = \"base\"\n",
    )
    .unwrap();
    fs::write(dir.join("env.toml"), "spring.profiles.active = \"prod\"\n").unwrap();
    fs::write(dir.join("app-prod.toml"), "[server]\nname = \"prod\"\n").unwrap();

    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .build()
        .unwrap();

    assert_eq!(
        container.config().get::<String>("server.name").unwrap(),
        "prod"
    );
}

#[test]
fn builder_profiles_take_priority_over_declared_ones() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(
        dir.join("app.toml"),
        "spring.profiles.active = \"local\"\n[server]\nname = \"base\"\n",
    )
    .unwrap();
    fs::write(dir.join("app-local.toml"), "[server]\nname = \"local\"\n").unwrap();
    fs::write(dir.join("app-dev.toml"), "[server]\nname = \"dev\"\n").unwrap();

    // `dev` is declared by the builder, `local` comes from the file and is
    // appended; both files load, later profiles win.
    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .profile("dev")
        .build()
        .unwrap();

    assert_eq!(
        container.config().get::<String>("server.name").unwrap(),
        "local"
    );
}

#[test]
fn declared_profile_activates_conditional_beans() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(dir.join("app.toml"), "spring.profiles.active = \"dev\"\n").unwrap();

    let definition = BeanDefinition::builder("profileOnly")
        .type_name("ProfileOnly")
        .when(spring_core::on_profile(["dev"]))
        .factory(|_container| Ok(Arc::new(ProfileOnly) as BeanInstance))
        .build();

    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .definitions(vec![definition])
        .build()
        .unwrap();
    container.refresh().unwrap();

    assert!(container.get("profileOnly").is_ok());
}

#[test]
fn builder_profile_activates_conditional_beans_despite_file_declaration() {
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path();
    fs::write(dir.join("app.toml"), "spring.profiles.active = \"local\"\n").unwrap();

    let definition = BeanDefinition::builder("devOnly")
        .type_name("DevOnly")
        .when(spring_core::on_profile(["dev"]))
        .factory(|_container| Ok(Arc::new(ProfileOnly) as BeanInstance))
        .build();

    // The builder's explicit profile wins over the file's declaration, so
    // both the profile file set and `on_profile` conditions follow `dev`.
    // The file-declared profile stays appended as an additional one.
    let container = SpringApplication::builder()
        .disable_dashboard()
        .config_dir(dir)
        .profile("dev")
        .definitions(vec![definition])
        .build()
        .unwrap();
    container.refresh().unwrap();

    assert_eq!(
        container
            .config()
            .get::<String>("spring.profiles.active")
            .unwrap(),
        "dev,local"
    );
    assert!(container.get("devOnly").is_ok());
}

struct ProfileOnly;
