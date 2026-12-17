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
        let value = read_config_file(path)?;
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
        let value = read_config_file(path)?;
        merge(&mut self.root, value);
        self.sources.push(path.display().to_string());
        Ok(())
    }

    /// Loads `{base}.{ext}` and, for each profile, `{base}-{profile}.{ext}`
    /// from `dir`, in declaration order.
    pub fn load_dir(dir: impl AsRef<Path>, base: &str, profiles: &[String]) -> SpringResult<Self> {
        let dir = dir.as_ref();
        let mut config = Self::empty();
        for extension in supported_extensions() {
            let path = dir.join(format!("{base}.{extension}"));
            if path.exists() {
                config.merge_file(&path)?;
            }
        }
        for profile in profiles {
            for extension in supported_extensions() {
                let path = dir.join(format!("{base}-{profile}.{extension}"));
                if path.exists() {
                    config.merge_file(&path)?;
                }
            }
        }
        Ok(config)
    }

    /// Merges another configuration on top of this one.
    pub fn merge_config(&mut self, other: Config) {
        merge(&mut self.root, other.root);
        self.sources.extend(other.sources);
    }

    /// Merges the files listed under `spring.config.import`, one level deep.
    /// Relative paths resolve against `base_dir`.
    pub fn apply_imports(&mut self, base_dir: impl AsRef<Path>) -> SpringResult<()> {
        let base_dir = base_dir.as_ref();
        let imports: Vec<String> = match self.lookup("spring.config.import") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            Some(Value::String(entry)) => vec![entry.clone()],
            _ => Vec::new(),
        };
        for entry in imports {
            let candidate = PathBuf::from(&entry);
            let path = if candidate.is_absolute() {
                candidate
            } else {
                base_dir.join(&candidate)
            };
            if !path.exists() {
                return Err(SpringError::Io {
                    message: format!("imported configuration `{}` does not exist", path.display()),
                });
            }
            self.merge_file(&path)?;
        }
        Ok(())
    }

    /// Applies `-Dkey=value` command line overrides. A bare `-Dkey` becomes
    /// `true`, matching the documented startup convention.
    pub fn with_cli_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut entries: Vec<(String, String)> = Vec::new();
        for arg in args {
            let arg = arg.into();
            let Some(spec) = arg.strip_prefix("-D") else {
                continue;
            };
            if spec.is_empty() {
                continue;
            }
            let (key, value) = match spec.split_once('=') {
                Some((key, value)) => (key, value),
                None => (spec, "true"),
            };
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            entries.push((key.to_string(), value.to_string()));
        }
        if entries.is_empty() {
            return self;
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
        for (key, value) in entries {
            set_path(&mut self.root, &key, parse_env_value(&value));
        }
        self.sources.push("command-line".to_string());
        self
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

/// Extension list used by `load_dir` and the `./application.*` convention
/// fallback. YAML entries only appear when the `yaml` feature is enabled, so
/// the default build never probes YAML files.
pub(crate) fn supported_extensions() -> &'static [&'static str] {
    #[cfg(feature = "yaml")]
    {
        &["toml", "json", "properties", "yaml", "yml"]
    }
    #[cfg(not(feature = "yaml"))]
    {
        &["toml", "json", "properties"]
    }
}

fn read_config_file(path: &Path) -> SpringResult<Value> {
    let text = fs::read_to_string(path).map_err(|err| SpringError::Io {
        message: format!("cannot read config file {}: {err}", path.display()),
    })?;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let parsed = match extension.as_str() {
        "json" => serde_json::from_str::<Value>(&text).map_err(|err| err.to_string()),
        "properties" | "props" | "conf" | "ini" => properties_to_json(&text),
        "yaml" | "yml" => yaml_to_json(path, &text),
        _ => toml_to_json(&text),
    };
    parsed.map_err(|message| SpringError::ConfigParse {
        message: format!("{}: {message}", path.display()),
    })
}

/// Parses a YAML file into the JSON tree. Without the `yaml` feature this is
/// a guiding error rather than a silent skip, so a stray `application.yaml`
/// never hides the actual configuration.
fn yaml_to_json(path: &Path, text: &str) -> Result<Value, String> {
    #[cfg(feature = "yaml")]
    {
        let _ = path;
        serde_yaml_ng::from_str::<Value>(text).map_err(|err| err.to_string())
    }
    #[cfg(not(feature = "yaml"))]
    {
        let _ = text;
        Err(format!(
            "YAML support requires the `spring` `yaml` feature (enable it with `spring = {{ features = [\"yaml\"] }}`); \
             ignoring `{}` is unsafe, so it is rejected",
            path.display()
        ))
    }
}

/// Minimal `key = value` parser: dotted keys build nested objects, scalars are
/// typed like environment variables, `#` and `!` start comments.
fn properties_to_json(input: &str) -> Result<Value, String> {
    let mut root = Value::Object(Map::new());
    for (index, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let Some((key, value)) = line.split_once('=').or_else(|| line.split_once(':')) else {
            return Err(format!("line {}: expected `key = value`", index + 1));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("line {}: empty key", index + 1));
        }
        let value = unquote(value.trim());
        set_path(&mut root, key, parse_env_value(&value));
    }
    Ok(root)
}

fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        return value[1..value.len() - 1].to_string();
    }
    value.to_string()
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

    #[cfg(feature = "yaml")]
    #[test]
    fn yaml_layered_profile_override() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("app.yaml"),
            "app:\n  name: base\n  port: 8080\ndb:\n  url: postgres://localhost/app\n",
        )
        .unwrap();
        fs::write(dir.path().join("app-dev.yaml"), "app:\n  name: dev\n").unwrap();

        let profiles = vec!["dev".to_string()];
        let config = Config::load_dir(dir.path(), "app", &profiles).unwrap();
        assert_eq!(config.get::<String>("app.name").unwrap(), "dev");
        assert_eq!(config.get::<u16>("app.port").unwrap(), 8080);
        assert_eq!(
            config.get::<String>("db.url").unwrap(),
            "postgres://localhost/app"
        );
        assert!(config
            .sources()
            .iter()
            .all(|source| source.ends_with(".yaml")));
    }

    #[cfg(feature = "yaml")]
    #[test]
    fn yaml_yml_extension_both_recognized() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("application.yml");
        fs::write(&path, "server:\n  port: 9000\n").unwrap();
        let config = Config::load_file(&path).unwrap();
        assert_eq!(config.get::<u16>("server.port").unwrap(), 9000);
    }

    #[cfg(not(feature = "yaml"))]
    #[test]
    fn yaml_without_feature_is_guiding_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.yaml");
        fs::write(&path, "app:\n  name: base\n").unwrap();
        let error = Config::load_file(&path).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("YAML support requires"),
            "message was: {message}"
        );
        assert!(message.contains("yaml"), "message was: {message}");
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
