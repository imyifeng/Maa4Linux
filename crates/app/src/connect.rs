//! `maa4linux connect`: drive the core actor through one connection.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use maa::{CaptureError, ConnectFailure, ConnectRequest, DeviceInfo, Session, SessionEvent};

use crate::AppError;
use crate::cli::ConnectArgs;
use crate::config::Config;
use crate::events::{self, EventPrinter, FollowOutcome};
use crate::launch::{self, Started};
use crate::paths::{Env, RuntimeLayout};
use crate::signals;

/// Command shown on the blocking page when the runtime is missing.
pub const RUNTIME_INSTALL_COMMAND: &str = "maa4linux runtime install";

/// Extra time allowed for the actor to load the core and resources.
const READY_TIMEOUT: Duration = Duration::from_secs(60);

/// One successful connection-test result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionReport {
    pub address: String,
    pub uuid: Option<String>,
    pub resolution: Option<(u32, u32)>,
    pub elapsed: Duration,
}

/// Locate an executable on `PATH` without asking the shell.
pub fn detect_adb() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_executable("adb", std::env::split_paths(&path))
}

/// First entry of `paths` that contains an executable `name`.
pub fn find_executable(name: &str, paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    paths.into_iter().find_map(|directory| {
        let candidate = directory.join(name);
        let metadata = fs::metadata(&candidate).ok()?;
        if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
            Some(candidate)
        } else {
            None
        }
    })
}

/// Test the connection on a background thread: load the core, connect and
/// report the device resolution and wall-clock duration.
///
/// `cancel` is checked between actor events so closing the window can stop a
/// pending test and join the actor (which releases the touch-backend adb
/// children) instead of leaving them behind.
pub fn probe(
    config: &Config,
    layout: &RuntimeLayout,
    request: &ConnectRequest,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<ConnectionReport, AppError> {
    let started = Instant::now();
    let session = launch::spawn_session(config, layout)?;
    probe_session(session, request, timeout, started, cancel)
}

/// Test an already-spawned actor. Kept public so tests can inject a fake core
/// through [`Session::spawn`].
pub fn probe_session(
    mut session: Session,
    request: &ConnectRequest,
    timeout: Duration,
    started: Instant,
    cancel: &AtomicBool,
) -> Result<ConnectionReport, AppError> {
    let ready_deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            session.shutdown();
            return Err(AppError::Interrupted);
        }
        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::Ready { .. }) => break,
            Ok(SessionEvent::InitFailed { reason }) => {
                session.shutdown();
                return Err(AppError::Init(reason));
            }
            Ok(_) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Timeout)
                if Instant::now() >= ready_deadline =>
            {
                session.shutdown();
                return Err(AppError::Init(
                    "timed out waiting for the core to become ready".to_owned(),
                ));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Init(
                    "the core actor stopped during initialization".to_owned(),
                ));
            }
        }
    }

    let ack = session.connect(request.clone(), timeout).map_err(|_| {
        AppError::Connect(ConnectFailure::CoreFailed {
            detail: "the core actor stopped before connecting".to_owned(),
        })
    })?;

    loop {
        if cancel.load(Ordering::Relaxed) {
            session.shutdown();
            return Err(AppError::Interrupted);
        }
        match ack.recv_timeout(TICK) {
            Ok(Ok(())) => break,
            Ok(Err(failure)) => {
                session.shutdown();
                return Err(AppError::Connect(failure));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before accepting the connection".to_owned(),
                }));
            }
        }
    }

    // The actor enforces the timeout itself; this deadline only covers a lost
    // event so a closed channel cannot hang the test thread forever.
    let deadline = Instant::now() + timeout + Duration::from_secs(5);
    loop {
        if cancel.load(Ordering::Relaxed) {
            session.shutdown();
            return Err(AppError::Interrupted);
        }
        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::State(maa::ConnectState::Connected { device })) => {
                let elapsed = started.elapsed();
                session.shutdown();
                return Ok(report(request, device, elapsed));
            }
            Ok(SessionEvent::State(maa::ConnectState::Failed { reason })) => {
                session.shutdown();
                return Err(AppError::Connect(reason));
            }
            Ok(SessionEvent::Closed) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before reporting a connection".to_owned(),
                }));
            }
            Ok(_) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                session.shutdown();
                return Err(AppError::Connect(ConnectFailure::Timeout {
                    after: timeout,
                }));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before reporting a connection".to_owned(),
                }));
            }
        }
    }
}

fn report(request: &ConnectRequest, device: DeviceInfo, elapsed: Duration) -> ConnectionReport {
    ConnectionReport {
        address: request.address.clone(),
        uuid: device.uuid,
        resolution: device.resolution,
        elapsed,
    }
}

/// How often a blocking wait wakes up to notice Ctrl-C / SIGTERM.
const TICK: Duration = Duration::from_millis(100);

/// Extra time the CLI waits for a capture reply beyond the actor's own timeout.
const CAPTURE_REPLY_TIMEOUT: Duration = Duration::from_secs(20);

pub fn run(args: ConnectArgs) -> Result<u8, AppError> {
    signals::install();

    let env = Env::from_process();
    let config_path = env.config_path()?;
    let config = Config::load(&config_path).map_err(|source| AppError::Config {
        path: config_path.clone(),
        source,
    })?;
    let layout = RuntimeLayout::resolve(&config, &env)?;

    let (request, timeout) = launch::Overrides::from(&args).resolve(&config.connection);

    let follow = args.follow;
    let printer = EventPrinter::new(args.json);
    let Started { mut session, .. } = launch::start(
        &config,
        &layout,
        &request,
        timeout,
        follow.then_some(&printer),
        follow,
    )?;

    if let Some(path) = args.screencap {
        save_screenshot(&session, &path, follow)?;
    }

    if follow {
        let outcome = events::follow_events(&session, &printer).map_err(AppError::Events)?;
        if outcome == FollowOutcome::Interrupted {
            session.shutdown();
            return Err(AppError::Interrupted);
        }
    }

    session.shutdown();
    Ok(0)
}

fn save_screenshot(session: &Session, path: &PathBuf, as_json: bool) -> Result<(), AppError> {
    let reply = session.capture().map_err(|_| {
        AppError::Capture(CaptureError::Core {
            reason: "the core actor stopped".to_owned(),
        })
    })?;

    let deadline = Instant::now() + CAPTURE_REPLY_TIMEOUT;
    let png = loop {
        match reply.recv_timeout(TICK) {
            Ok(Ok(png)) => break png,
            Ok(Err(error)) => return Err(AppError::Capture(error)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                return Err(AppError::Capture(CaptureError::Timeout {
                    after: CAPTURE_REPLY_TIMEOUT,
                }));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Capture(CaptureError::Core {
                    reason: "the core actor stopped".to_owned(),
                }));
            }
        }
    };

    let (width, height) = png_size(&png).ok_or(AppError::InvalidScreenshot)?;
    fs::write(path, &png).map_err(|source| AppError::Screenshot {
        path: path.clone(),
        source,
    })?;

    launch::status(
        as_json,
        format!(
            "screenshot: {} ({width}x{height}, {} bytes)",
            path.display(),
            png.len()
        ),
    );
    Ok(())
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }

    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use maa::{CoreApi, CoreEvent, CoreFactory, TaskSpec, TouchMode};

    use super::*;

    #[test]
    fn png_size_reads_the_ihdr() {
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);

        assert_eq!(png_size(&png), Some((1920, 1080)));
    }

    #[test]
    fn png_size_rejects_other_data() {
        assert_eq!(png_size(b""), None);
        assert_eq!(png_size(b"not a png at all, definitely not"), None);

        let mut bad_signature = vec![0u8; 32];
        bad_signature[12..16].copy_from_slice(b"IHDR");
        assert_eq!(png_size(&bad_signature), None);
    }

    struct FakeCore {
        connected: bool,
        failure: Option<ConnectFailure>,
        shutdown: Arc<AtomicBool>,
    }

    impl CoreApi for FakeCore {
        fn version(&self) -> String {
            "fake-core".to_owned()
        }

        fn probe(&mut self, _request: &ConnectRequest) -> Result<(), ConnectFailure> {
            match &self.failure {
                Some(failure) => Err(failure.clone()),
                None => Ok(()),
            }
        }

        fn set_touch_mode(&mut self, _mode: TouchMode) -> Result<(), String> {
            Ok(())
        }

        fn async_connect(&mut self, _request: &ConnectRequest) -> Result<i32, String> {
            Ok(1)
        }

        fn connected(&mut self) -> bool {
            self.connected
        }

        fn append_task(&mut self, _task: &TaskSpec) -> Result<i32, String> {
            Err("not used".to_owned())
        }

        fn start(&mut self) -> Result<(), String> {
            Err("not used".to_owned())
        }

        fn stop(&mut self) -> Result<(), String> {
            Err("not used".to_owned())
        }

        fn take_events(&mut self) -> Vec<CoreEvent> {
            Vec::new()
        }

        fn take_image(&mut self) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }

        fn device_info(&mut self) -> DeviceInfo {
            DeviceInfo {
                uuid: Some("fake-device".to_owned()),
                resolution: Some((1280, 720)),
            }
        }
    }

    impl Drop for FakeCore {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
        }
    }

    struct FakeFactory {
        connected: bool,
        failure: Option<ConnectFailure>,
        shutdown: Arc<AtomicBool>,
    }

    impl CoreFactory for FakeFactory {
        fn open(self: Box<Self>) -> Result<Box<dyn CoreApi>, String> {
            Ok(Box::new(FakeCore {
                connected: self.connected,
                failure: self.failure,
                shutdown: self.shutdown,
            }))
        }
    }

    fn fake_session(
        connected: bool,
        failure: Option<ConnectFailure>,
    ) -> (Session, Arc<AtomicBool>) {
        let shutdown = Arc::new(AtomicBool::new(false));
        let session = Session::spawn(Box::new(FakeFactory {
            connected,
            failure,
            shutdown: Arc::clone(&shutdown),
        }));
        (session, shutdown)
    }

    fn request() -> ConnectRequest {
        ConnectRequest::new("adb", "emulator-5554", "General", TouchMode::Maatouch)
    }

    #[test]
    fn probe_reports_resolution_and_elapsed_and_joins_the_actor() {
        let started = Instant::now();
        let (session, shutdown) = fake_session(true, None);
        let report = probe_session(
            session,
            &request(),
            Duration::from_secs(2),
            started,
            &AtomicBool::new(false),
        )
        .expect("probe succeeds");

        assert_eq!(report.address, "emulator-5554");
        assert_eq!(report.resolution, Some((1280, 720)));
        assert_eq!(report.uuid.as_deref(), Some("fake-device"));
        assert!(report.elapsed >= Duration::ZERO);
        assert!(
            shutdown.load(Ordering::SeqCst),
            "the probe must shut the actor down before returning"
        );
    }

    #[test]
    fn probe_reports_the_classified_connection_failure() {
        let (session, shutdown) = fake_session(
            false,
            Some(ConnectFailure::AdbNotFound {
                adb_path: "/missing/adb".to_owned(),
            }),
        );
        let error = probe_session(
            session,
            &request(),
            Duration::from_secs(2),
            Instant::now(),
            &AtomicBool::new(false),
        )
        .expect_err("probe fails");

        assert!(matches!(
            error,
            AppError::Connect(ConnectFailure::AdbNotFound { .. })
        ));
        assert!(error.to_string().contains("/missing/adb"));
        assert!(shutdown.load(Ordering::SeqCst));
    }

    #[test]
    fn probe_times_out_at_the_connect_timeout() {
        let (session, _shutdown) = fake_session(false, None);
        let error = probe_session(
            session,
            &request(),
            Duration::from_millis(150),
            Instant::now(),
            &AtomicBool::new(false),
        )
        .expect_err("probe times out");

        assert!(matches!(
            error,
            AppError::Connect(ConnectFailure::Timeout { .. })
        ));
        assert!(error.to_string().contains("timed out"));
    }

    #[test]
    fn probe_can_be_cancelled_without_waiting_for_the_timeout() {
        let (session, shutdown) = fake_session(false, None);
        let cancel = Arc::new(AtomicBool::new(false));
        let canceller = Arc::clone(&cancel);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            canceller.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let error = probe_session(
            session,
            &request(),
            Duration::from_secs(30),
            started,
            &cancel,
        )
        .expect_err("cancelled");

        assert!(matches!(error, AppError::Interrupted));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(shutdown.load(Ordering::SeqCst));
    }

    #[test]
    fn find_executable_skips_missing_and_non_executable_files() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("tempdir");
        let installed = directory.path().join("installed").join("adb");
        fs::create_dir_all(installed.parent().expect("parent")).expect("mkdir");
        fs::write(&installed, b"#!/bin/sh\n").expect("write");
        let mut permissions = fs::metadata(&installed).expect("metadata").permissions();
        permissions.set_mode(0o644);
        fs::set_permissions(&installed, permissions).expect("chmod");

        let empty = directory.path().join("empty").join("adb");
        fs::create_dir_all(empty.parent().expect("parent")).expect("mkdir");
        fs::write(&empty, b"#!/bin/sh\n").expect("write");
        let mut permissions = fs::metadata(&empty).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&empty, permissions).expect("chmod");

        let found = find_executable(
            "adb",
            vec![
                directory.path().join("missing"),
                directory.path().join("installed"),
                directory.path().join("empty"),
            ],
        );
        assert_eq!(found, Some(empty));
    }
}
