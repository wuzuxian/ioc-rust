use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{SpringError, SpringResult};

/// A layered, immutable configuration tree.
///
/// Precedence (low to high): base TOML file, profile TOML file, environment
/// variables, programmatic overrides. Strings are stored as JSON values so the
/// dashboard can render them and `bind` can use serde.
#[derive(Clone, Debug, Default)]
pub struct Config {
    root: Value,
    sources: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ConfigSource {
    pub name: String,
    pub kind: String,
}

impl Config {
    pub fn empty() -> Self {
        Self {
            root: Value::Object(Map::new()),
            sources: Vec::new(),
        }
    }

    pub fn from_toml_str(input: &str) -> SpringResult<Self> {
        let value = toml_to_json(input).map_err(|message| SpringError::ConfigParse { message })?;
        Ok(Self {
            root: value,
            sources: vec!["inline".to_string()],
        })
    }

    pub fn load_file(path: impl AsRef<Path>) -> SpringResult<Self> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|err| SpringError::Io {
            message: format!("cannot read config file {}: {err}", path.display()),
        })?;
        let value = toml_to_json(&text).map_err(|err| SpringError::ConfigParse {
            message: format!("{}: {err}", path.display()),
        })?;
        Ok(Self {
            root: value,
            sources: vec![path.display().to_string()],
        })
    }

    /// Loads `application.toml` and, when a profile is given and the profile
    /// file exists, merges `application-{profile}.toml` on top.
    pub fn load(base: impl AsRef<Path>, profile: Option<&str>) -> SpringResult<Self> {
        let base = base.as_ref();
        let mut config = Self::load_file(base)?;

        if let Some(profile) = profile {
            let stem = base
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("application");
            let extension = base
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("toml");
            let profile_path = base.with_file_name(format!("{stem}-{profile}.{extension}"));
            if profile_path.exists() {
                config.merge_file(&profile_path)?;
            }
        }

        Ok(config)
    }

    pub fn load_optional(path: impl AsRef<Path>, profile: Option<&str>) -> SpringResult<Self> {
        let path = path.as_ref();
        if path.exists() {
            Self::load(path, profile)
        } else {
            Ok(Self::empty())
        }
    }

    pub fn merge_file(&mut self, path: impl AsRef<Path>) -> SpringResult<()> {
        let path = path.as_ref();
        let text = fs::read_to_string(path).map_err(|err| SpringError::Io {
            message: format!("cannot read config file {}: {err}", path.display()),
        })?;
        let value = toml_to_json(&text).map_err(|err| SpringError::ConfigParse {
            message: format!("{}: {err}", path.display()),
        })?;
        merge(&mut self.root, value);
        self.sources.push(path.display().to_string());
        Ok(())
    }

    pub fn merge_json(&mut self, value: Value) {
        merge(&mut self.root, value);
    }

    pub fn set(&mut self, key: &str, value: Value) {
        set_path(&mut self.root, key, value);
    }

    /// Sets `key` only when it is not defined yet, so programmatic defaults
    /// stay below every file and environment layer.
    pub fn set_if_missing(&mut self, key: &str, value: Value) {
        if self.lookup(key).is_none() {
            set_path(&mut self.root, key, value);
        }
    }

    /// Like [`Config::set_if_missing`], but parses the value the same way
    /// `SPRING_*` environment variables are parsed.
    pub fn set_default_str(&mut self, key: &str, value: &str) {
        self.set_if_missing(key, parse_env_value(value));
    }

    /// Records a source label without changing values, so the dashboard can
    /// explain where the configuration came from.
    pub fn push_source(&mut self, source: impl Into<String>) {
        self.sources.push(source.into());
    }

    /// Applies environment variables such as `SPRING_GREETING__PREFIX=Hi`
    /// (`__` becomes `.`, the rest is lowercased) with the given prefix.
    pub fn with_env(mut self, prefix: &str) -> Self {
        let mut vars: Vec<(String, String)> = env::vars()
            .filter(|(key, _)| key.starts_with(prefix))
            .collect();
        vars.sort();
        for (key, value) in vars {
            let raw = &key[prefix.len()..];
            if raw.is_empty() {
                continue;
            }
            let path = raw.to_ascii_lowercase().replace("__", ".");
            let parsed = parse_env_value(&value);
            set_path(&mut self.root, &path, parsed);
        }
        self.sources.push(format!("environment:{prefix}*"));
        self
    }

    pub fn raw(&self) -> &Value {
        &self.root
    }

    pub fn sources(&self) -> Vec<String> {
        self.sources.clone()
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> SpringResult<T> {
        let value = self.lookup(key).ok_or_else(|| SpringError::MissingConfig {
            key: key.to_string(),
        })?;
        serde_json::from_value(value.clone()).map_err(|err| SpringError::Config {
            key: key.to_string(),
            message: err.to_string(),
        })
    }

    pub fn get_optional<T: DeserializeOwned>(&self, key: &str) -> SpringResult<Option<T>> {
        match self.lookup(key) {
            Some(value) => serde_json::from_value(value.clone())
                .map(Some)
                .map_err(|err| SpringError::Config {
                    key: key.to_string(),
                    message: err.to_string(),
                }),
            None => Ok(None),
        }
    }

    pub fn get_or<T: DeserializeOwned>(&self, key: &str, default: T) -> SpringResult<T> {
        match self.lookup(key) {
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(|err| SpringError::Config {
                    key: key.to_string(),
                    message: err.to_string(),
                })
            }
            None => Ok(default),
        }
    }

    /// Like `get_or`, but the default is a JSON literal. Generated code uses
    /// this for annotation defaults such as `#[value("port", default = 8080)]`
    /// so the value can be typed after deserialization.
    pub fn get_or_json<T: DeserializeOwned>(
        &self,
        key: &str,
        default_json: &str,
    ) -> SpringResult<T> {
        match self.lookup(key) {
            Some(value) => {
                serde_json::from_value(value.clone()).map_err(|err| SpringError::Config {
                    key: key.to_string(),
                    message: err.to_string(),
                })
            }
            None => serde_json::from_str(default_json).map_err(|err| SpringError::Config {
                key: key.to_string(),
                message: format!("invalid default value `{default_json}`: {err}"),
            }),
        }
    }

    /// Binds a whole subtree to a `Deserialize` struct. A missing prefix yields
    /// an empty object so `#[serde(default)]` still works.
    pub fn bind<T: DeserializeOwned>(&self, prefix: &str) -> SpringResult<T> {
        let value = if prefix.trim().is_empty() {
            self.root.clone()
        } else {
            self.lookup(prefix)
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()))
        };
        serde_json::from_value(value).map_err(|err| SpringError::Config {
            key: prefix.to_string(),
            message: err.to_string(),
        })
    }

    pub fn lookup(&self, key: &str) -> Option<&Value> {
        if key.trim().is_empty() {
            return Some(&self.root);
        }
        let mut current = &self.root;
        for segment in key.split('.') {
            if segment.is_empty() {
                continue;
            }
            if let Some(array_index) = segment
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|index| index.parse::<usize>().ok())
            {
                current = current.get(array_index)?;
                continue;
            }
            current = current.get(segment)?;
        }
        Some(current)
    }

    /// Returns a copy of the tree with sensitive values masked. This is what
    /// the dashboard API serves.
    pub fn redacted(&self) -> Value {
        redact(&self.root)
    }

    pub fn is_empty(&self) -> bool {
        self.root
            .as_object()
            .map(|map| map.is_empty())
            .unwrap_or(false)
    }

    pub fn path_for_profile(base: &Path, profile: &str) -> PathBuf {
        let stem = base
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("application");
        let extension = base
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("toml");
        base.with_file_name(format!("{stem}-{profile}.{extension}"))
    }
}

fn toml_to_json(input: &str) -> Result<Value, String> {
    let toml_value: toml::Value = input
        .parse()
        .map_err(|err: toml::de::Error| err.to_string())?;
    serde_json::to_value(toml_value).map_err(|err| err.to_string())
}

fn merge(target: &mut Value, source: Value) {
    match (target, source) {
        (Value::Object(target), Value::Object(source)) => {
            for (key, value) in source {
                match target.get_mut(&key) {
                    Some(existing) => merge(existing, value),
                    None => {
                        target.insert(key, value);
                    }
                }
            }
        }
        (target, source) => *target = source,
    }
}

fn set_path(root: &mut Value, key: &str, value: Value) {
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let segments: Vec<&str> = key
        .split('.')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        *root = value;
        return;
    }
    let mut current = root;
    for (index, segment) in segments.iter().enumerate() {
        let is_last = index + 1 == segments.len();
        if is_last {
            current
                .as_object_mut()
                .expect("parent was created as an object")
                .insert((*segment).to_string(), value);
            return;
        }
        let object = current
            .as_object_mut()
            .expect("parent was created as an object");
        current = object
            .entry((*segment).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

fn parse_env_value(value: &str) -> Value {
    if value.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if value.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if let Ok(integer) = value.parse::<i64>() {
        return Value::Number(integer.into());
    }
    if let Ok(float) = value.parse::<f64>() {
        if let Some(number) = serde_json::Number::from_f64(float) {
            return Value::Number(number);
        }
    }
    Value::String(value.to_string())
}

fn redact(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut redacted = Map::new();
            for (key, child) in map {
                if key_looks_sensitive(key) {
                    redacted.insert(key.clone(), Value::String("********".to_string()));
                } else {
                    redacted.insert(key.clone(), redact(child));
                }
            }
            Value::Object(redacted)
        }
        Value::Array(values) => Value::Array(values.iter().map(redact).collect()),
        other => other.clone(),
    }
}

fn key_looks_sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token",
        "credential",
        "private_key",
        "apikey",
        "api_key",
    ]
    .iter()
    .any(|needle| key.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nested_values_and_arrays() {
        let config = Config::from_toml_str(
            r#"
            [server]
            port = 8080
            hosts = ["a", "b"]

            [server.tls]
            enabled = true
            "#,
        )
        .unwrap();

        assert_eq!(config.get::<u16>("server.port").unwrap(), 8080);
        assert_eq!(config.get::<String>("server.hosts.[0]").unwrap(), "a");
        assert!(config.get::<bool>("server.tls.enabled").unwrap());
        assert!(config.get::<String>("missing.key").is_err());
    }

    #[test]
    fn profile_config_overrides_base() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("application.toml");
        fs::write(&base, "[app]\nname = \"base\"\nport = 1\n").unwrap();
        fs::write(
            dir.path().join("application-dev.toml"),
            "[app]\nname = \"dev\"\n",
        )
        .unwrap();

        let config = Config::load(&base, Some("dev")).unwrap();
        assert_eq!(config.get::<String>("app.name").unwrap(), "dev");
        assert_eq!(config.get::<u16>("app.port").unwrap(), 1);
    }

    #[test]
    fn binds_prefix_with_serde() {
        #[derive(serde::Deserialize, Debug)]
        struct App {
            name: String,
            #[serde(default)]
            retries: u8,
        }

        let config = Config::from_toml_str("[app]\nname = \"spring-rs\"\n").unwrap();
        let app: App = config.bind("app").unwrap();
        assert_eq!(app.name, "spring-rs");
        assert_eq!(app.retries, 0);
    }

    #[test]
    fn redacts_secret_keys_recursively() {
        let config =
            Config::from_toml_str("[db]\npassword = \"hunter2\"\nhost = \"localhost\"\n").unwrap();
        let redacted = config.redacted();
        assert_eq!(redacted["db"]["password"], "********");
        assert_eq!(redacted["db"]["host"], "localhost");
    }

    #[test]
    fn env_override_uses_double_underscore() {
        temp_env::set_var("SPRING_TEST__GREETING__PREFIX", "Hi");
        let config = Config::empty().with_env("SPRING_");
        temp_env::remove_var("SPRING_TEST__GREETING__PREFIX");
        assert_eq!(config.get::<String>("test.greeting.prefix").unwrap(), "Hi");
    }

    // Small local helper so tests do not need the temp_env crate.
    mod temp_env {
        use std::env;

        pub fn set_var(key: &str, value: &str) {
            env::set_var(key, value);
        }

        pub fn remove_var(key: &str) {
            env::remove_var(key);
        }
    }
}
