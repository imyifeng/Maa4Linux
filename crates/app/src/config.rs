//! `config.json` (schema v2).
//!
//! The file is intentionally human-editable. Missing fields take defaults,
//! unknown fields are preserved under `extra` so a newer client can add
//! fields without an older one silently dropping them. Schema v1 files are
//! migrated on load; the next write is always v2.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self as sync_mpsc, Sender as SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Map, Value, json};

pub use maa::TouchMode;

/// The schema version this build writes.
pub const SCHEMA_VERSION: u32 = 2;

/// Device addresses kept in history.
pub const MAX_ADDRESS_HISTORY: usize = 10;

/// Delays a config write so a burst of edits becomes one atomic replace.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(200);

/// Top-level configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Always [`SCHEMA_VERSION`] in memory; v1 input is migrated on load.
    pub version: u32,
    pub core: CoreConfig,
    pub runtime: RuntimeConfig,
    pub connection: ConnectionConfig,
    pub tasks: Vec<TaskConfig>,
    pub ui: UiConfig,
    /// Unknown top-level fields, kept for forward compatibility.
    pub extra: Map<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            core: CoreConfig::default(),
            runtime: RuntimeConfig::default(),
            connection: ConnectionConfig::default(),
            tasks: Vec::new(),
            ui: UiConfig::default(),
            extra: Map::new(),
        }
    }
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
    /// Previously used addresses, newest first, de-duplicated.
    pub address_history: Vec<String>,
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
        let address = "127.0.0.1:5555".to_owned();
        Self {
            adb_path: "adb".to_owned(),
            address_history: vec![address.clone()],
            address,
            config_name: "General".to_owned(),
            touch_mode: TouchMode::default(),
            timeout: Duration::from_secs(30),
            kill_adb_on_exit: false,
            extra: Map::new(),
        }
    }
}

impl ConnectionConfig {
    /// Build a connection request from the form values.
    pub fn connect_request(&self) -> maa::ConnectRequest {
        maa::ConnectRequest::new(
            self.adb_path.clone(),
            self.address.clone(),
            self.config_name.clone(),
            self.touch_mode,
        )
    }

    /// Move `address` to the front of the history, de-duplicating it and
    /// keeping at most [`MAX_ADDRESS_HISTORY`] entries.
    pub fn remember_address(&mut self, address: &str) {
        remember_address(&mut self.address_history, address);
    }
}

/// Add one address to the history: trimmed, de-duplicated, newest first,
/// capped at [`MAX_ADDRESS_HISTORY`]. Blank addresses are ignored.
pub fn remember_address(history: &mut Vec<String>, address: &str) {
    let address = address.trim();
    if address.is_empty() {
        return;
    }
    history.retain(|entry| entry != address);
    history.insert(0, address.to_owned());
    history.truncate(MAX_ADDRESS_HISTORY);
}

/// `ui.*`
#[derive(Debug, Clone, PartialEq)]
pub struct UiConfig {
    pub theme: ThemeMode,
    pub language: String,
    pub extra: Map<String, Value>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Light,
            language: "zh-CN".to_owned(),
            extra: Map::new(),
        }
    }
}

/// `ui.theme`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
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

/// The queue a fresh config starts with: the six cards in their default
/// order, all enabled, with the fixed default parameters from [`maa`].
pub fn default_task_queue() -> Vec<TaskConfig> {
    maa::TaskType::DEFAULT_QUEUE
        .iter()
        .map(|&task| {
            let spec = maa::TaskSpec::default_for(task);
            TaskConfig {
                task_type: task.as_str().to_owned(),
                enabled: true,
                params: spec.params_json(),
                extra: Map::new(),
            }
        })
        .collect()
}

/// One `tasks[]` entry. `type` is kept as a string here; typed task
/// parameters arrive with the task commands.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskConfig {
    pub task_type: String,
    /// Disabled cards are not sent to the core at all.
    pub enabled: bool,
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

/// Error returned while writing `config.json`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ConfigSaveError {
    pub message: String,
}

impl ConfigSaveError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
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

    /// Parse schema v1 or v2 from JSON text. v1 is migrated to v2 in memory.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let value: Value =
            serde_json::from_str(text).map_err(|error| ConfigError::Syntax(error.to_string()))?;
        let object = expect_object("$", &value)?;

        let mut config = Self::default();
        for (key, value) in object {
            match key.as_str() {
                "version" => {
                    parse_version(value)?;
                }
                "core" => config.core = CoreConfig::parse(value)?,
                "runtime" => config.runtime = RuntimeConfig::parse(value)?,
                "connection" => config.connection = ConnectionConfig::parse(value)?,
                "tasks" => config.tasks = parse_tasks(value)?,
                "ui" => config.ui = UiConfig::parse(value)?,
                other => {
                    config.extra.insert(other.to_owned(), value.clone());
                }
            }
        }

        // v1 is migrated field by field during parsing (enabled defaults to
        // true, ui defaults, address history from the current address). The
        // only observable difference is the version written back.
        config.version = SCHEMA_VERSION;
        Ok(config)
    }

    /// Serialize to a JSON value, always as schema v2.
    pub fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert("version".to_owned(), json!(SCHEMA_VERSION));
        object.insert("core".to_owned(), self.core.to_value());
        object.insert("runtime".to_owned(), self.runtime.to_value());
        object.insert("connection".to_owned(), self.connection.to_value());
        object.insert(
            "tasks".to_owned(),
            Value::Array(self.tasks.iter().map(TaskConfig::to_value).collect()),
        );
        object.insert("ui".to_owned(), self.ui.to_value());
        Value::Object(object)
    }

    /// Serialize as pretty JSON with a trailing newline.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(&self.to_value())
            .expect("config values are always serializable");
        text.push('\n');
        text
    }

    /// Write the config with a temporary file + atomic replace.
    pub fn save(&self, path: &Path) -> Result<(), ConfigSaveError> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|error| {
            ConfigSaveError::new(format!(
                "cannot create config directory {}: {error}",
                parent.display()
            ))
        })?;

        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
            ConfigSaveError::new(format!(
                "cannot create a temporary file in {}: {error}",
                parent.display()
            ))
        })?;
        file.write_all(self.to_json().as_bytes()).map_err(|error| {
            ConfigSaveError::new(format!(
                "cannot write config at {}: {error}",
                path.display()
            ))
        })?;
        file.as_file().sync_all().map_err(|error| {
            ConfigSaveError::new(format!(
                "cannot flush config at {}: {error}",
                path.display()
            ))
        })?;
        file.persist(path).map_err(|error| {
            ConfigSaveError::new(format!(
                "cannot replace config at {}: {}",
                path.display(),
                error.error
            ))
        })?;
        Ok(())
    }

    /// Move a successful address to the front of the history.
    pub fn remember_address(&mut self, address: &str) {
        self.connection.remember_address(address);
    }

    /// Seed the six default task cards when the queue has never been written.
    ///
    /// An existing queue is never extended, reordered or overwritten: once
    /// the user has any tasks, this is a no-op. Returns whether it seeded.
    pub fn ensure_default_queue(&mut self) -> bool {
        if !self.tasks.is_empty() {
            return false;
        }
        self.tasks = default_task_queue();
        true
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

    fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert("cpu_ocr".to_owned(), json!(self.cpu_ocr));
        Value::Object(object)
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

    fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert(
            "root".to_owned(),
            match &self.root {
                Some(root) => json!(root),
                None => Value::Null,
            },
        );
        Value::Object(object)
    }
}

impl ConnectionConfig {
    fn parse(value: &Value) -> Result<Self, ConfigError> {
        let object = expect_object("connection", value)?;
        let mut connection = Self::default();
        let mut saw_history = false;

        for (key, value) in object {
            match key.as_str() {
                "adb_path" => {
                    connection.adb_path = expect_string("connection.adb_path", value)?.to_owned()
                }
                "address" => {
                    connection.address = expect_string("connection.address", value)?.to_owned()
                }
                "address_history" => {
                    connection.address_history = parse_address_history(value)?;
                    saw_history = true;
                }
                "config" => {
                    connection.config_name = expect_string("connection.config", value)?.to_owned()
                }
                "touch_mode" => {
                    connection.touch_mode = parse_touch_mode("connection.touch_mode", value)?
                }
                "timeout" | "timeout_seconds" => {
                    let field = format!("connection.{key}");
                    let seconds = value
                        .as_u64()
                        .ok_or_else(|| ConfigError::invalid(&field, "a positive integer", value))?;
                    if seconds == 0 {
                        return Err(ConfigError::invalid(&field, "a positive integer", value));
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

        // v1 files have no history; seed it from the current address. An
        // explicitly empty v2 list stays empty (the user cleared it).
        if !saw_history {
            connection.address_history = initial_history(&connection.address);
        }
        Ok(connection)
    }

    fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert("adb_path".to_owned(), json!(self.adb_path));
        object.insert("address".to_owned(), json!(self.address));
        object.insert(
            "address_history".to_owned(),
            Value::Array(
                self.address_history
                    .iter()
                    .map(|entry| json!(entry))
                    .collect(),
            ),
        );
        object.insert("config".to_owned(), json!(self.config_name));
        object.insert("touch_mode".to_owned(), json!(self.touch_mode.as_str()));
        object.insert("timeout".to_owned(), json!(self.timeout.as_secs()));
        object.insert("kill_adb_on_exit".to_owned(), json!(self.kill_adb_on_exit));
        Value::Object(object)
    }
}

impl UiConfig {
    fn parse(value: &Value) -> Result<Self, ConfigError> {
        let object = expect_object("ui", value)?;
        let mut ui = Self::default();

        for (key, value) in object {
            match key.as_str() {
                "theme" => {
                    let raw = expect_string("ui.theme", value)?;
                    ui.theme = ThemeMode::parse(raw).ok_or_else(|| {
                        ConfigError::invalid("ui.theme", r#""light" or "dark""#, value)
                    })?;
                }
                "language" => {
                    let raw = expect_string("ui.language", value)?;
                    if raw.trim().is_empty() {
                        return Err(ConfigError::invalid(
                            "ui.language",
                            "a non-empty string",
                            value,
                        ));
                    }
                    ui.language = raw.to_owned();
                }
                other => {
                    ui.extra.insert(other.to_owned(), value.clone());
                }
            }
        }
        Ok(ui)
    }

    fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert("theme".to_owned(), json!(self.theme.as_str()));
        object.insert("language".to_owned(), json!(self.language));
        Value::Object(object)
    }
}

impl TaskConfig {
    fn to_value(&self) -> Value {
        let mut object = self.extra.clone();
        object.insert("type".to_owned(), json!(self.task_type));
        object.insert("enabled".to_owned(), json!(self.enabled));
        object.insert("params".to_owned(), self.params.clone());
        Value::Object(object)
    }
}

fn parse_version(value: &Value) -> Result<u32, ConfigError> {
    match value.as_u64() {
        Some(version) if version == 1 || version == 2 => Ok(version as u32),
        _ => Err(ConfigError::invalid("version", "the integer 1 or 2", value)),
    }
}

fn parse_address_history(value: &Value) -> Result<Vec<String>, ConfigError> {
    let array = value.as_array().ok_or_else(|| {
        ConfigError::invalid("connection.address_history", "an array of strings", value)
    })?;

    array
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let field = format!("connection.address_history[{index}]");
            let raw = expect_string(&field, entry)?;
            if raw.trim().is_empty() {
                return Err(ConfigError::invalid(
                    field,
                    "a non-empty address string",
                    entry,
                ));
            }
            Ok(raw.to_owned())
        })
        .collect()
}

fn initial_history(address: &str) -> Vec<String> {
    let mut history = Vec::new();
    remember_address(&mut history, address);
    history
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
        enabled: true,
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
            "enabled" => {
                task.enabled = value.as_bool().ok_or_else(|| {
                    ConfigError::invalid(format!("{prefix}.enabled"), "true or false", value)
                })?;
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

enum WriteCommand {
    Debounced(Config),
    Immediately(Config),
    Flush(SyncSender<()>),
    Shutdown,
}

/// Serializes config writes on a dedicated thread.
///
/// `schedule` coalesces bursts for the debounce window (200 ms by default),
/// `save_now` is used for changes that must reach disk immediately (theme),
/// and `flush` blocks until every queued write is on disk. Dropping the
/// writer flushes the pending snapshot before the thread exits.
#[derive(Debug)]
pub struct ConfigWriter {
    path: PathBuf,
    commands: SyncSender<WriteCommand>,
    errors: Arc<Mutex<Option<ConfigSaveError>>>,
    join: Option<JoinHandle<()>>,
}

impl ConfigWriter {
    pub fn spawn(path: PathBuf, debounce: Duration) -> Self {
        let (commands, receiver) = sync_mpsc::channel();
        let errors = Arc::new(Mutex::new(None));
        let thread_errors = Arc::clone(&errors);
        let thread_path = path.clone();
        let join = thread::Builder::new()
            .name("maa4linux-config-writer".to_owned())
            .spawn(move || {
                run_writer(&thread_path, debounce, &receiver, &thread_errors);
            })
            .expect("failed to spawn the config writer thread");

        Self {
            path,
            commands,
            errors,
            join: Some(join),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queue a snapshot; the latest snapshot wins after the debounce window.
    pub fn schedule(&self, config: Config) {
        let _ = self.commands.send(WriteCommand::Debounced(config));
    }

    /// Write a snapshot without waiting for the debounce window.
    pub fn save_now(&self, config: Config) {
        let _ = self.commands.send(WriteCommand::Immediately(config));
    }

    /// Wait until every queued write has been attempted.
    pub fn flush(&self) -> Result<(), ConfigSaveError> {
        let (ack, done) = sync_mpsc::channel();
        if self.commands.send(WriteCommand::Flush(ack)).is_err() {
            return Err(self.take_error().unwrap_or_else(|| {
                ConfigSaveError::new("the config writer stopped before flushing")
            }));
        }
        let _ = done.recv();
        match self.take_error() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Take the most recent background write error, if any.
    pub fn take_error(&self) -> Option<ConfigSaveError> {
        self.errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

impl Drop for ConfigWriter {
    fn drop(&mut self) {
        let _ = self.commands.send(WriteCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_writer(
    path: &Path,
    debounce: Duration,
    receiver: &sync_mpsc::Receiver<WriteCommand>,
    errors: &Mutex<Option<ConfigSaveError>>,
) {
    let mut pending: Option<Config> = None;

    loop {
        let command = if pending.is_some() {
            match receiver.recv_timeout(debounce) {
                Ok(command) => Some(command),
                Err(sync_mpsc::RecvTimeoutError::Timeout) => {
                    write_pending(path, &mut pending, errors);
                    None
                }
                Err(sync_mpsc::RecvTimeoutError::Disconnected) => {
                    write_pending(path, &mut pending, errors);
                    return;
                }
            }
        } else {
            match receiver.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        };

        match command {
            None => {}
            Some(WriteCommand::Debounced(config)) => {
                pending = Some(config);
            }
            Some(WriteCommand::Immediately(config)) => {
                pending = None;
                record(path, &config, errors);
            }
            Some(WriteCommand::Flush(ack)) => {
                write_pending(path, &mut pending, errors);
                let _ = ack.send(());
            }
            Some(WriteCommand::Shutdown) => {
                write_pending(path, &mut pending, errors);
                return;
            }
        }
    }
}

fn write_pending(
    path: &Path,
    pending: &mut Option<Config>,
    errors: &Mutex<Option<ConfigSaveError>>,
) {
    if let Some(config) = pending.take() {
        record(path, &config, errors);
    }
}

fn record(path: &Path, config: &Config, errors: &Mutex<Option<ConfigSaveError>>) {
    if let Err(error) = config.save(path) {
        *errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn defaults_are_schema_v2() {
        let config = Config::parse("{}").expect("empty object is valid");
        assert_eq!(config.version, 2);
        assert_eq!(config.runtime.root, None);
        assert_eq!(config.connection.adb_path, "adb");
        assert_eq!(config.connection.address, "127.0.0.1:5555");
        assert_eq!(config.connection.address_history, vec!["127.0.0.1:5555"]);
        assert_eq!(config.connection.config_name, "General");
        assert_eq!(config.connection.touch_mode, TouchMode::Maatouch);
        assert_eq!(config.connection.timeout, Duration::from_secs(30));
        assert!(!config.connection.kill_adb_on_exit);
        assert_eq!(config.ui.theme, ThemeMode::Light);
        assert_eq!(config.ui.language, "zh-CN");
        assert!(config.tasks.is_empty());
    }

    #[test]
    fn missing_file_means_defaults() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = Config::load(&directory.path().join("missing.json")).expect("load");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn full_v1_document_is_parsed_and_migrated() {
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

        assert_eq!(config.version, 2);
        assert_eq!(config.runtime.root.as_deref(), Some(Path::new("/opt/maa")));
        assert_eq!(config.connection.adb_path, "/usr/bin/adb");
        assert_eq!(config.connection.address, "emulator-5554");
        assert_eq!(
            config.connection.address_history,
            vec!["emulator-5554".to_owned()]
        );
        assert_eq!(config.connection.touch_mode, TouchMode::Minitouch);
        assert_eq!(config.connection.timeout, Duration::from_secs(12));
        assert!(config.connection.kill_adb_on_exit);
        assert_eq!(config.tasks.len(), 2);
        assert!(config.tasks.iter().all(|task| task.enabled));
        assert_eq!(config.ui, UiConfig::default());
        assert_eq!(config.tasks[1].task_type, "Fight");
        assert_eq!(config.tasks[1].params["stage"], "1-7");
    }

    #[test]
    fn v2_document_round_trips_with_unknown_fields() {
        let original = Config::parse(
            r#"{
                "version": 2,
                "future_top": true,
                "runtime": {"root": "/opt/maa", "future_runtime": [1]},
                "connection": {
                    "adb_path": "adb",
                    "address": "emulator-5554",
                    "address_history": ["emulator-5554", "192.168.1.2:5555"],
                    "future_connection": {"nested": 1}
                },
                "tasks": [
                    {"type": "StartUp", "enabled": false, "params": {"client_type": "Official"}, "future_task": "keep-me"},
                    {"type": "Fight", "enabled": true, "params": {"stage": "1-7"}}
                ],
                "ui": {"theme": "dark", "language": "zh-CN", "future_ui": 3}
            }"#,
        )
        .expect("valid v2 config");

        assert_eq!(original.version, 2);
        assert!(!original.tasks[0].enabled);
        assert_eq!(original.ui.theme, ThemeMode::Dark);
        assert_eq!(original.connection.address_history.len(), 2);

        let reparsed = Config::parse(&original.to_json()).expect("round-trip");
        assert_eq!(reparsed, original);
        assert_eq!(reparsed.extra["future_top"], json!(true));
        assert_eq!(reparsed.runtime.extra["future_runtime"], json!([1]));
        assert_eq!(
            reparsed.connection.extra["future_connection"],
            json!({"nested": 1})
        );
        assert_eq!(reparsed.tasks[0].extra["future_task"], json!("keep-me"));
        assert_eq!(reparsed.ui.extra["future_ui"], json!(3));
    }

    #[test]
    fn an_empty_task_list_is_seeded_with_the_six_default_cards() {
        let mut config = Config::parse("{}").expect("valid");
        assert!(config.ensure_default_queue());

        let types: Vec<&str> = config
            .tasks
            .iter()
            .map(|task| task.task_type.as_str())
            .collect();
        assert_eq!(
            types,
            ["StartUp", "Fight", "Infrast", "Recruit", "Mall", "Award"]
        );
        assert!(config.tasks.iter().all(|task| task.enabled));
        assert_eq!(config.tasks[1].params["stage"], json!(""));
        assert_eq!(config.tasks[1].params["series"], json!(0));
        assert_eq!(config.tasks[3].params["times"], json!(4));
    }

    #[test]
    fn seeding_leaves_an_existing_queue_alone() {
        let mut config = Config::parse(
            r#"{"tasks":[{"type":"Fight","enabled":false,"params":{"stage":"1-7","times":2}}]}"#,
        )
        .expect("valid");

        assert!(!config.ensure_default_queue());
        assert_eq!(config.tasks.len(), 1);
        assert!(!config.tasks[0].enabled);
        assert_eq!(config.tasks[0].params["stage"], "1-7");
    }

    #[test]
    fn the_seeded_queue_round_trips_through_json() {
        let mut config = Config::default();
        config.ensure_default_queue();

        let reparsed = Config::parse(&config.to_json()).expect("round-trip");
        assert_eq!(reparsed, config);
    }

    #[test]
    fn the_four_task_card_params_round_trip_and_keep_unknown_keys() {
        let config = Config::parse(
            r#"{
                "version": 2,
                "tasks": [
                    {
                        "type": "Recruit",
                        "params": {"times": 6, "confirm": [3, 4, 5, 6], "future_recruit": 1}
                    },
                    {
                        "type": "Infrast",
                        "params": {
                            "mode": 20000,
                            "facility": ["Trade", "Power", "Dorm"],
                            "drones": "PureGold",
                            "future_infrast": {"plan": "custom"}
                        }
                    },
                    {
                        "type": "Mall",
                        "params": {"only_buy_discount": true, "visit_friends": false, "future_mall": [1]}
                    },
                    {
                        "type": "Award",
                        "params": {"award": false, "mail": true, "future_award": "keep"}
                    }
                ]
            }"#,
        )
        .expect("valid config");

        let reparsed = Config::parse(&config.to_json()).expect("round-trip");
        assert_eq!(reparsed, config);

        assert_eq!(reparsed.tasks[0].params["times"], json!(6));
        assert_eq!(reparsed.tasks[0].params["confirm"], json!([3, 4, 5, 6]));
        assert_eq!(reparsed.tasks[0].params["future_recruit"], json!(1));

        assert_eq!(reparsed.tasks[1].params["mode"], json!(20_000));
        assert_eq!(
            reparsed.tasks[1].params["facility"],
            json!(["Trade", "Power", "Dorm"])
        );
        assert_eq!(reparsed.tasks[1].params["drones"], json!("PureGold"));
        assert_eq!(
            reparsed.tasks[1].params["future_infrast"],
            json!({"plan": "custom"})
        );

        assert_eq!(reparsed.tasks[2].params["only_buy_discount"], json!(true));
        assert_eq!(reparsed.tasks[2].params["visit_friends"], json!(false));
        assert_eq!(reparsed.tasks[2].params["future_mall"], json!([1]));

        assert_eq!(reparsed.tasks[3].params["award"], json!(false));
        assert_eq!(reparsed.tasks[3].params["mail"], json!(true));
        assert_eq!(reparsed.tasks[3].params["future_award"], json!("keep"));
    }

    #[test]
    fn v2_timeout_field_is_parsed_and_written() {
        let config =
            Config::parse(r#"{"version":2,"connection":{"timeout":12}}"#).expect("valid config");
        assert_eq!(config.connection.timeout, Duration::from_secs(12));

        let value = config.to_value();
        assert_eq!(value["connection"]["timeout"], json!(12));
        assert!(value["connection"].get("timeout_seconds").is_none());
    }

    #[test]
    fn v1_timeout_seconds_is_migrated_to_timeout() {
        let config =
            Config::parse(r#"{"version":1,"connection":{"timeout_seconds":7}}"#).expect("valid");
        assert_eq!(config.connection.timeout, Duration::from_secs(7));
        assert_eq!(config.to_value()["connection"]["timeout"], json!(7));
    }

    #[test]
    fn clearing_address_history_stays_cleared_after_a_round_trip() {
        let mut config =
            Config::parse(r#"{"connection":{"address":"emulator-5554"}}"#).expect("valid config");
        assert_eq!(config.connection.address_history, vec!["emulator-5554"]);
        config.connection.address_history.clear();

        let reparsed = Config::parse(&config.to_json()).expect("round-trip");
        assert!(reparsed.connection.address_history.is_empty());
        assert_eq!(reparsed.connection.address, "emulator-5554");
    }

    #[test]
    fn address_history_is_newest_first_deduped_and_capped() {
        let mut history = Vec::new();
        for index in 0..12 {
            remember_address(&mut history, &format!("device-{index}"));
        }
        assert_eq!(history.len(), MAX_ADDRESS_HISTORY);
        assert_eq!(history[0], "device-11");
        assert_eq!(history[9], "device-2");

        remember_address(&mut history, "device-5");
        assert_eq!(history.len(), MAX_ADDRESS_HISTORY);
        assert_eq!(history[0], "device-5");
        assert_eq!(
            history.iter().filter(|entry| *entry == "device-5").count(),
            1
        );

        remember_address(&mut history, "  device-7  ");
        assert_eq!(history[0], "device-7");
        assert_eq!(
            history.iter().filter(|entry| *entry == "device-7").count(),
            1
        );

        let before = history.clone();
        remember_address(&mut history, "   ");
        assert_eq!(history, before);
    }

    #[test]
    fn connect_request_uses_the_form_values() {
        let connection = ConnectionConfig {
            adb_path: "/usr/bin/adb".to_owned(),
            address: "emulator-5554".to_owned(),
            touch_mode: TouchMode::Adb,
            ..ConnectionConfig::default()
        };

        let request = connection.connect_request();
        assert_eq!(request.adb_path, "/usr/bin/adb");
        assert_eq!(request.address, "emulator-5554");
        assert_eq!(request.touch_mode, TouchMode::Adb);
    }

    #[test]
    fn save_creates_parents_and_writes_v2() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("nested").join("config.json");
        let mut config = Config::default();
        config.connection.address = "emulator-5554".to_owned();
        config.remember_address("emulator-5554");

        config.save(&path).expect("save");
        let text = fs::read_to_string(&path).expect("read");
        let saved = Config::parse(&text).expect("parse");
        assert_eq!(saved.version, 2);
        assert_eq!(saved.connection.address_history[0], "emulator-5554");

        let entries: Vec<_> = fs::read_dir(path.parent().expect("parent"))
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.json")]);
    }

    #[test]
    fn writer_flushes_pending_snapshots() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.json");
        let writer = ConfigWriter::spawn(path.clone(), Duration::from_millis(20));

        let mut first = Config::default();
        first.connection.address = "first".to_owned();
        writer.schedule(first);
        let mut second = Config::default();
        second.connection.address = "second".to_owned();
        writer.schedule(second);

        writer.flush().expect("flush");
        let saved = Config::load(&path).expect("load");
        assert_eq!(saved.connection.address, "second");
    }

    #[test]
    fn writer_debounces_until_flush() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.json");
        let writer = ConfigWriter::spawn(path.clone(), Duration::from_secs(30));

        writer.schedule(Config::default());
        thread::sleep(Duration::from_millis(100));
        assert!(!path.exists(), "a debounced write must not land yet");

        writer.flush().expect("flush");
        assert!(path.exists());
    }

    #[test]
    fn writer_save_now_does_not_wait_for_the_debounce() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.json");
        let writer = ConfigWriter::spawn(path.clone(), Duration::from_secs(30));

        let mut config = Config::default();
        config.ui.theme = ThemeMode::Dark;
        writer.save_now(config);

        let deadline = Instant::now() + Duration::from_secs(2);
        while !path.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let saved = Config::load(&path).expect("load");
        assert_eq!(saved.ui.theme, ThemeMode::Dark);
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
        let error =
            Config::parse(r#"{"core":{"cpu_ocr":"yes"}}"#).expect_err("a string is not a boolean");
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
            assert!(error.to_string().contains("connection.timeout"), "{error}");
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
    fn invalid_address_history_is_rejected() {
        for json in [
            r#"{"connection":{"address_history":"emulator-5554"}}"#,
            r#"{"connection":{"address_history":[""]}}"#,
            r#"{"connection":{"address_history":[42]}}"#,
        ] {
            let error = Config::parse(json).expect_err("invalid history must fail");
            assert!(
                error.to_string().contains("connection.address_history"),
                "{error}"
            );
        }
    }

    #[test]
    fn invalid_task_enabled_is_rejected() {
        let error = Config::parse(r#"{"tasks":[{"type":"Fight","enabled":"yes"}]}"#)
            .expect_err("enabled must be a boolean");
        assert!(error.to_string().contains("tasks[0].enabled"), "{error}");
    }

    #[test]
    fn invalid_ui_theme_and_language_are_rejected() {
        let error = Config::parse(r#"{"ui":{"theme":"system"}}"#).expect_err("bad theme");
        assert!(error.to_string().contains("ui.theme"), "{error}");

        let error = Config::parse(r#"{"ui":{"language":""}}"#).expect_err("empty language");
        assert!(error.to_string().contains("ui.language"), "{error}");
    }

    #[test]
    fn invalid_json_is_reported() {
        let error = Config::parse("{ not json").expect_err("must fail");
        assert!(error.to_string().contains("invalid JSON"));
    }

    #[test]
    fn unsupported_schema_version_is_rejected() {
        let error = Config::parse(r#"{"version":3}"#).expect_err("version 3 is not supported");
        let message = error.to_string();
        assert!(message.contains("`version`"), "{message}");
        assert!(message.contains("the integer 1 or 2"), "{message}");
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
        assert!(config.tasks[0].enabled);
    }
}
