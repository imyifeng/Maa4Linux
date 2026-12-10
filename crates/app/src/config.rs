//! `config.json` (schema v1).
//!
//! The file is intentionally human-editable. Missing fields take defaults,
//! unknown fields are preserved under `extra` so a newer client can add
//! fields without an older one silently dropping them.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value, json};

pub use maa::TouchMode;

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    pub core: CoreConfig,
    pub runtime: RuntimeConfig,
    pub connection: ConnectionConfig,
    pub tasks: Vec<TaskConfig>,
    /// Unknown top-level fields, kept for forward compatibility.
    pub extra: Map<String, Value>,
}

/// `core.*`
#[derive(Debug, Clone, PartialEq)]
pub struct CoreConfig {
    /// `AsstSetStaticOption(CpuOCR)`: run OCR on the CPU instead of trying
    /// to use the GPU. On by default because GPU OCR needs extra drivers.
    pub cpu_ocr: bool,
    pub extra: Map<String, Value>,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            cpu_ocr: true,
            extra: Map::new(),
        }
    }
}

/// `runtime.*`
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RuntimeConfig {
    /// Runtime root containing `libMaaCore.so` and `resource/`.
    pub root: Option<PathBuf>,
    pub extra: Map<String, Value>,
}

/// `connection.*`
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionConfig {
    pub adb_path: String,
    pub address: String,
    /// MaaCore connection profile name (`AsstConnect`'s `config` argument).
    pub config_name: String,
    pub touch_mode: TouchMode,
    /// How long `maa4linux connect` waits before giving up.
    pub timeout: Duration,
    /// Ask MaaCore to stop the adb server when the assistant is destroyed
    /// (`KillAdbOnExit`). Off by default: the adb server is shared by every
    /// client on the machine, so killing it surprises other tools.
    pub kill_adb_on_exit: bool,
    pub extra: Map<String, Value>,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            adb_path: "adb".to_owned(),
            address: "127.0.0.1:5555".to_owned(),
            config_name: "General".to_owned(),
            touch_mode: TouchMode::default(),
            timeout: Duration::from_secs(30),
            kill_adb_on_exit: false,
            extra: Map::new(),
        }
    }
}

fn parse_touch_mode(field: &str, value: &Value) -> Result<TouchMode, ConfigError> {
    let raw = expect_string(field, value)?;
    match raw {
        "maatouch" => Ok(TouchMode::Maatouch),
        "minitouch" => Ok(TouchMode::Minitouch),
        "adb" => Ok(TouchMode::Adb),
        _ => Err(ConfigError::invalid(
            field,
            r#"one of "maatouch", "minitouch", "adb""#,
            value,
        )),
    }
}

/// One `tasks[]` entry. `type` is kept as a string here; typed task
/// parameters arrive with the task commands.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskConfig {
    pub task_type: String,
    pub params: Value,
    pub extra: Map<String, Value>,
}

/// A schema validation error. `field` is a dotted path such as
/// `connection.touch_mode` or `tasks[0].type`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("invalid JSON: {0}")]
    Syntax(String),
    #[error("field `{field}`: expected {expected}, got {got}")]
    Invalid {
        field: String,
        expected: String,
        got: String,
    },
}

impl ConfigError {
    fn invalid(field: impl Into<String>, expected: impl Into<String>, got: &Value) -> Self {
        Self::Invalid {
            field: field.into(),
            expected: expected.into(),
            got: describe(got),
        }
    }
}

/// Error returned while reading `config.json`.
#[derive(Debug, thiserror::Error)]
pub enum ConfigLoadError {
    #[error("cannot read file: {0}")]
    Read(#[source] std::io::Error),
    #[error("{0}")]
    Parse(#[from] ConfigError),
}

impl Config {
    /// Read a config file. A missing file means "all defaults".
    pub fn load(path: &Path) -> Result<Self, ConfigLoadError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(ConfigLoadError::Parse),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(ConfigLoadError::Read(error)),
        }
    }

    /// Parse schema v1 from JSON text.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| ConfigError::Syntax(error.to_string()))?;
        let object = expect_object("$", &value)?;

        let mut config = Self::default();
        for (key, value) in object {
            match key.as_str() {
                "version" => validate_version(value)?,
                "core" => config.core = CoreConfig::parse(value)?,
                "runtime" => config.runtime = RuntimeConfig::parse(value)?,
                "connection" => config.connection = ConnectionConfig::parse(value)?,
                "tasks" => config.tasks = parse_tasks(value)?,
                other => {
                    config.extra.insert(other.to_owned(), value.clone());
                }
            }
        }
        Ok(config)
    }
}

impl CoreConfig {
    fn parse(value: &Value) -> Result<Self, ConfigError> {
        let object = expect_object("core", value)?;
        let mut core = Self::default();

        for (key, value) in object {
            match key.as_str() {
                "cpu_ocr" => {
                    core.cpu_ocr = value.as_bool().ok_or_else(|| {
                        ConfigError::invalid("core.cpu_ocr", "true or false", value)
                    })?
                }
                other => {
                    core.extra.insert(other.to_owned(), value.clone());
                }
            }
        }
        Ok(core)
    }
}

impl RuntimeConfig {
    fn parse(value: &Value) -> Result<Self, ConfigError> {
        let object = expect_object("runtime", value)?;
        let mut runtime = Self::default();

        for (key, value) in object {
            match key.as_str() {
                "root" => {
                    if value.is_null() {
                        runtime.root = None;
                    } else {
                        let raw = expect_string("runtime.root", value)?;
                        if raw.trim().is_empty() {
                            return Err(ConfigError::invalid(
                                "runtime.root",
                                "a non-empty path string",
                                value,
                            ));
                        }
                        runtime.root = Some(PathBuf::from(raw));
                    }
                }
                other => {
                    runtime.extra.insert(other.to_owned(), value.clone());
                }
            }
        }
        Ok(runtime)
    }
}

impl ConnectionConfig {
    fn parse(value: &Value) -> Result<Self, ConfigError> {
        let object = expect_object("connection", value)?;
        let mut connection = Self::default();

        for (key, value) in object {
            match key.as_str() {
                "adb_path" => {
                    connection.adb_path = expect_string("connection.adb_path", value)?.to_owned()
                }
                "address" => {
                    connection.address = expect_string("connection.address", value)?.to_owned()
                }
                "config" => {
                    connection.config_name = expect_string("connection.config", value)?.to_owned()
                }
                "touch_mode" => {
                    connection.touch_mode = parse_touch_mode("connection.touch_mode", value)?
                }
                "timeout_seconds" => {
                    let seconds = value.as_u64().ok_or_else(|| {
                        ConfigError::invalid(
                            "connection.timeout_seconds",
                            "a positive integer",
                            value,
                        )
                    })?;
                    if seconds == 0 {
                        return Err(ConfigError::invalid(
                            "connection.timeout_seconds",
                            "a positive integer",
                            value,
                        ));
                    }
                    connection.timeout = Duration::from_secs(seconds);
                }
                "kill_adb_on_exit" => {
                    connection.kill_adb_on_exit = value.as_bool().ok_or_else(|| {
                        ConfigError::invalid("connection.kill_adb_on_exit", "true or false", value)
                    })?
                }
                other => {
                    connection.extra.insert(other.to_owned(), value.clone());
                }
            }
        }
        Ok(connection)
    }
}

fn validate_version(value: &Value) -> Result<(), ConfigError> {
    if value.as_u64() == Some(1) {
        return Ok(());
    }
    Err(ConfigError::invalid("version", "the integer 1", value))
}

fn parse_tasks(value: &Value) -> Result<Vec<TaskConfig>, ConfigError> {
    let array = value
        .as_array()
        .ok_or_else(|| ConfigError::invalid("tasks", "an array of task objects", value))?;

    array
        .iter()
        .enumerate()
        .map(|(index, value)| parse_task(index, value))
        .collect()
}

fn parse_task(index: usize, value: &Value) -> Result<TaskConfig, ConfigError> {
    let prefix = format!("tasks[{index}]");
    let object = expect_object(&prefix, value)?;

    let mut task = TaskConfig {
        task_type: String::new(),
        params: json!({}),
        extra: Map::new(),
    };

    for (key, value) in object {
        match key.as_str() {
            "type" => {
                let raw = expect_string(&format!("{prefix}.type"), value)?;
                if raw.trim().is_empty() {
                    return Err(ConfigError::invalid(
                        format!("{prefix}.type"),
                        "a non-empty string",
                        value,
                    ));
                }
                task.task_type = raw.to_owned();
            }
            "params" => {
                let params = expect_object(&format!("{prefix}.params"), value)?;
                task.params = Value::Object(params.clone());
            }
            other => {
                task.extra.insert(other.to_owned(), value.clone());
            }
        }
    }

    if task.task_type.is_empty() {
        return Err(ConfigError::Invalid {
            field: format!("{prefix}.type"),
            expected: "a non-empty string".to_owned(),
            got: "missing".to_owned(),
        });
    }

    Ok(task)
}

fn expect_object<'a>(field: &str, value: &'a Value) -> Result<&'a Map<String, Value>, ConfigError> {
    value
        .as_object()
        .ok_or_else(|| ConfigError::invalid(field, "a JSON object", value))
}

fn expect_string<'a>(field: &str, value: &'a Value) -> Result<&'a str, ConfigError> {
    value
        .as_str()
        .ok_or_else(|| ConfigError::invalid(field, "a string", value))
}

fn describe(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => format!("boolean {value}"),
        Value::Number(value) => format!("number {value}"),
        Value::String(value) => format!("string {value:?}"),
        Value::Array(_) => "array".to_owned(),
        Value::Object(_) => "object".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_schema_v1() {
        let config = Config::parse("{}").expect("empty object is valid");
        assert_eq!(config.runtime.root, None);
        assert_eq!(config.connection.adb_path, "adb");
        assert_eq!(config.connection.address, "127.0.0.1:5555");
        assert_eq!(config.connection.config_name, "General");
        assert_eq!(config.connection.touch_mode, TouchMode::Maatouch);
        assert_eq!(config.connection.timeout, Duration::from_secs(30));
        assert!(!config.connection.kill_adb_on_exit);
        assert!(config.tasks.is_empty());
    }

    #[test]
    fn missing_file_means_defaults() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = Config::load(&directory.path().join("missing.json")).expect("load");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn full_document_is_parsed() {
        let config = Config::parse(
            r#"{
                "version": 1,
                "runtime": {"root": "/opt/maa"},
                "connection": {
                    "adb_path": "/usr/bin/adb",
                    "address": "emulator-5554",
                    "config": "General",
                    "touch_mode": "minitouch",
                    "timeout_seconds": 12,
                    "kill_adb_on_exit": true
                },
                "tasks": [
                    {"type": "StartUp", "params": {"client_type": "Official"}},
                    {"type": "Fight", "params": {"stage": "1-7", "times": 3}}
                ]
            }"#,
        )
        .expect("valid config");

        assert_eq!(config.runtime.root.as_deref(), Some(Path::new("/opt/maa")));
        assert_eq!(config.connection.adb_path, "/usr/bin/adb");
        assert_eq!(config.connection.address, "emulator-5554");
        assert_eq!(config.connection.touch_mode, TouchMode::Minitouch);
        assert_eq!(config.connection.timeout, Duration::from_secs(12));
        assert!(config.connection.kill_adb_on_exit);
        assert_eq!(config.tasks.len(), 2);
        assert_eq!(config.tasks[1].task_type, "Fight");
        assert_eq!(config.tasks[1].params["stage"], "1-7");
    }

    #[test]
    fn unknown_fields_are_preserved() {
        let config = Config::parse(
            r#"{
                "future_top": true,
                "runtime": {"root": "/opt/maa", "future_runtime": [1]},
                "connection": {"future_connection": {"nested": 1}},
                "tasks": [{"type": "StartUp", "future_task": "keep-me"}]
            }"#,
        )
        .expect("valid config");

        assert_eq!(config.extra["future_top"], json!(true));
        assert_eq!(config.runtime.extra["future_runtime"], json!([1]));
        assert_eq!(
            config.connection.extra["future_connection"],
            json!({"nested": 1})
        );
        assert_eq!(config.tasks[0].extra["future_task"], json!("keep-me"));
    }

    #[test]
    fn cpu_ocr_defaults_to_on_and_can_be_disabled() {
        assert!(Config::default().core.cpu_ocr);

        let config = Config::parse(r#"{"core":{"cpu_ocr":false}}"#).expect("valid config");
        assert!(!config.core.cpu_ocr);
    }

    #[test]
    fn invalid_cpu_ocr_is_rejected() {
        let error = Config::parse(r#"{"core":{"cpu_ocr":"yes"}}"#)
            .expect_err("a string is not a boolean");
        let message = error.to_string();
        assert!(message.contains("core.cpu_ocr"), "{message}");
        assert!(message.contains("true or false"), "{message}");
    }

    #[test]
    fn invalid_touch_mode_names_the_field_and_expected_values() {
        let error = Config::parse(r#"{"connection":{"touch_mode":"bogus"}}"#)
            .expect_err("bogus touch mode must fail");
        let message = error.to_string();
        assert!(message.contains("connection.touch_mode"), "{message}");
        assert!(message.contains("maatouch"), "{message}");
        assert!(message.contains("minitouch"), "{message}");
        assert!(message.contains("adb"), "{message}");
    }

    #[test]
    fn invalid_type_names_the_field_and_expected_type() {
        let error =
            Config::parse(r#"{"connection":{"adb_path":42}}"#).expect_err("a number is not a path");
        let message = error.to_string();
        assert!(message.contains("connection.adb_path"), "{message}");
        assert!(message.contains("expected a string"), "{message}");
        assert!(message.contains("got number 42"), "{message}");
    }

    #[test]
    fn invalid_timeout_is_rejected() {
        for json in [
            r#"{"connection":{"timeout_seconds":0}}"#,
            r#"{"connection":{"timeout_seconds":-1}}"#,
            r#"{"connection":{"timeout_seconds":"30"}}"#,
        ] {
            let error = Config::parse(json).expect_err("invalid timeout must fail");
            assert!(
                error.to_string().contains("connection.timeout_seconds"),
                "{error}"
            );
        }
    }

    #[test]
    fn invalid_kill_adb_on_exit_is_rejected() {
        let error = Config::parse(r#"{"connection":{"kill_adb_on_exit":"yes"}}"#)
            .expect_err("a string is not a boolean");
        let message = error.to_string();
        assert!(message.contains("connection.kill_adb_on_exit"), "{message}");
        assert!(message.contains("true or false"), "{message}");
    }

    #[test]
    fn invalid_json_is_reported() {
        let error = Config::parse("{ not json").expect_err("must fail");
        assert!(error.to_string().contains("invalid JSON"));
    }

    #[test]
    fn unsupported_schema_version_is_rejected() {
        let error = Config::parse(r#"{"version":2}"#).expect_err("version 2 is not v1");
        let message = error.to_string();
        assert!(message.contains("`version`"), "{message}");
        assert!(message.contains("the integer 1"), "{message}");
    }

    #[test]
    fn task_without_type_is_rejected() {
        let error = Config::parse(r#"{"tasks":[{"params":{}}]}"#).expect_err("type is required");
        let message = error.to_string();
        assert!(message.contains("tasks[0].type"), "{message}");
        assert!(message.contains("non-empty string"), "{message}");
    }

    #[test]
    fn params_default_to_an_empty_object() {
        let config = Config::parse(r#"{"tasks":[{"type":"StartUp"}]}"#).expect("valid");
        assert_eq!(config.tasks[0].params, json!({}));
    }
}
