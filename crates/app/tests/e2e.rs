//! Real-device end-to-end tests, gated by `MAA4LINUX_TEST_SERIAL`.
//!
//! With the variable unset every test returns immediately, so plain
//! `cargo test` never needs a device. With it set, the tests drive the real
//! `maa4linux` binary against a real MaaCore and the connected device:
//!
//! - `connect --screencap` must connect and save a valid PNG;
//! - `run --task StartUp` must emit the task-chain start and the launch
//!   phase, and finish with a readable terminal state.
//!
//! The runtime is the one installed by `scripts/m0-demo.sh`
//! (`<repo>/.dev/e2e/runtime`); `MAA4LINUX_TEST_RUNTIME` (an unpacked MAA
//! directory) and `MAA4LINUX_DATA_DIR` are also accepted.
//!
//! Run with:
//! `MAA4LINUX_TEST_SERIAL=emulator-5554 cargo test -p maa4linux --test e2e`

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_maa4linux");

/// Upper bound for the whole `StartUp` run. MaaCore's own wait for the main
/// screen is shorter; this only guards against a hung process.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(420);

/// Grace period between the demo's SIGINT and SIGKILL.
const STOP_GRACE: Duration = Duration::from_secs(30);

/// Tests share one device, so they must not drive it concurrently even when
/// the harness runs them in parallel.
static DEVICE: Mutex<()> = Mutex::new(());

fn device() -> MutexGuard<'static, ()> {
    DEVICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The gate. An empty value counts as unset.
fn serial() -> Option<String> {
    match env::var("MAA4LINUX_TEST_SERIAL") {
        Ok(value) if !value.trim().is_empty() => Some(value),
        _ => None,
    }
}

struct E2e {
    directory: TempDir,
    config_home: PathBuf,
    home: PathBuf,
    data_dir: PathBuf,
    runtime_root: PathBuf,
}

impl E2e {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();

        Self {
            config_home: base.join("config"),
            home: base.join("home"),
            data_dir: base.join("data"),
            runtime_root: find_runtime(),
            directory,
        }
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    /// A device-free child: no inherited config, logs, or runtime overrides.
    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", self.data_dir.join("xdg-data"))
            .env("HOME", &self.home)
            .env("MAA4LINUX_DATA_DIR", &self.data_dir)
            .env("MAA4LINUX_RUNTIME_ROOT", &self.runtime_root)
            .env_remove("MAA4LINUX_RELEASE_API");
        command
    }

    fn write_stdout(&self, name: &str) -> (PathBuf, File) {
        let path = self.root().join(name);
        let file = File::create(&path).expect("stdout file");
        (path, file)
    }
}

/// Resolve an installed runtime without making `MAA4LINUX_TEST_RUNTIME`
/// mandatory: `scripts/m0-demo.sh` puts one in `.dev/e2e`.
fn find_runtime() -> PathBuf {
    if let Some(root) = env::var_os("MAA4LINUX_TEST_RUNTIME") {
        return PathBuf::from(root);
    }

    let data_dir = env::var_os("MAA4LINUX_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root().join(".dev").join("e2e"));
    let nested = data_dir.join("runtime");
    for candidate in [nested, data_dir] {
        if candidate.join("libMaaCore.so").is_file() {
            return candidate;
        }
    }

    panic!(
        "no MaaCore runtime found; run `scripts/m0-demo.sh` first, or set \
         MAA4LINUX_TEST_RUNTIME to an unpacked MAA directory \
         (looked in {})",
        workspace_root().join(".dev/e2e/runtime").display()
    );
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root")
}

fn run(command: &mut Command) -> std::process::Output {
    command.output().expect("spawn maa4linux")
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn connect_reports_success_and_saves_a_valid_png() {
    let Some(serial) = serial() else {
        return;
    };
    let _device = device();
    let env = E2e::new();
    let screenshot = env.root().join("connected.png");

    let output = run(env.command().args([
        "connect",
        "--address",
        &serial,
        "--timeout",
        "60",
        "--screencap",
        screenshot.to_str().expect("utf-8 screenshot path"),
    ]));

    assert_eq!(
        output.status.code(),
        Some(0),
        "connect failed\nstdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    let stdout = stdout(&output);
    assert!(stdout.contains("connected:"), "{stdout}");
    assert!(stdout.contains(&serial), "{stdout}");
    assert!(stdout.contains("screenshot:"), "{stdout}");

    let bytes = fs::read(&screenshot).expect("screenshot file");
    assert!(
        bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "screenshot is not a PNG ({} bytes)",
        bytes.len()
    );
    assert!(bytes.len() >= 24, "PNG is too short: {} bytes", bytes.len());
    assert_eq!(&bytes[12..16], b"IHDR", "PNG has no IHDR");
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("width"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("height"));
    assert!(width > 0 && height > 0, "{width}x{height}");
}

#[test]
fn startup_event_stream_contains_the_launch_phase() {
    let Some(serial) = serial() else {
        return;
    };
    let _device = device();
    let env = E2e::new();
    let (events_path, events) = env.write_stdout("startup-events.jsonl");
    let stderr_path = env.root().join("startup-stderr.log");
    let errors = File::create(&stderr_path).expect("stderr file");

    let child = env
        .command()
        .args([
            "run",
            "--task",
            "StartUp",
            "--address",
            &serial,
            "--timeout",
            "60",
            "--json",
        ])
        .stdout(Stdio::from(events))
        .stderr(Stdio::from(errors))
        .spawn()
        .expect("spawn maa4linux");
    let status = wait_with_cap(child, STARTUP_TIMEOUT);

    let stdout = fs::read_to_string(&events_path).expect("event stream");
    let stderr = fs::read_to_string(&stderr_path).expect("stderr");
    let code = status.code();
    assert!(
        matches!(code, Some(0) | Some(6)),
        "unexpected exit {code:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let events: Vec<Value> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|error| panic!("not JSON: {error}: {line}"))
        })
        .collect();
    assert!(!events.is_empty(), "no events; stderr:\n{stderr}");

    assert!(
        events
            .iter()
            .any(|event| { event["kind"] == "TaskChain" && event["taskchain"] == "StartUp" }),
        "no StartUp task-chain event:\n{stdout}"
    );

    // `StartGameTask` is the core's "start the game" sub-task; `StartUpBegin`
    // is the first resource task of the chain. Either proves the launch phase
    // ran, before the (expected) wait for the login/main screen.
    let launch_phase = events.iter().any(|event| {
        event["kind"] == "SubTask"
            && (event["subtask"] == "StartGameTask" || event["details"]["task"] == "StartUpBegin")
    });
    assert!(
        launch_phase,
        "no StartGameTask/StartUpBegin sub-task:\n{stdout}"
    );

    let result = events
        .iter()
        .find(|event| event["kind"] == "RunResult")
        .unwrap_or_else(|| panic!("no terminal RunResult event:\n{stdout}"));
    let outcome = result["result"].as_str().unwrap_or_default();
    assert!(
        matches!(outcome, "Completed" | "Failed"),
        "unexpected terminal state: {result}"
    );
    if outcome == "Failed" {
        let reasons = result["reasons"]
            .as_array()
            .unwrap_or_else(|| panic!("failed without reasons: {result}"));
        assert!(!reasons.is_empty(), "failed without reasons: {result}");
        assert!(
            reasons
                .iter()
                .all(|reason| reason.as_str().is_some_and(|text| !text.trim().is_empty())),
            "unreadable failure reason: {result}"
        );
    }
}

/// Wait for `child`, interrupting it with SIGINT after `cap`, then SIGKILL
/// after a grace period.
fn wait_with_cap(mut child: Child, cap: Duration) -> ExitStatus {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if started.elapsed() < cap {
            thread::sleep(Duration::from_millis(100));
            continue;
        }

        // SAFETY: signalling our own child with a constant signal number.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGINT);
        }
        let grace = Instant::now();
        while grace.elapsed() < STOP_GRACE {
            if let Some(status) = child.try_wait().expect("try_wait") {
                return status;
            }
            thread::sleep(Duration::from_millis(100));
        }
        child.kill().expect("kill StartUp");
        panic!("StartUp did not finish within {}s (SIGKILL)", cap.as_secs());
    }
}
