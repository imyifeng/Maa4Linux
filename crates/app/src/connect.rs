//! `maa4linux connect`: drive the core actor through one connection.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use maa::{
    CaptureError, ConnectFailure, ConnectRequest, ConnectState, CoreConfig, RealCoreFactory,
    Session, SessionEvent,
};

use crate::AppError;
use crate::cli::ConnectArgs;
use crate::config::Config;
use crate::events::{self, FollowOutcome, Printer};
use crate::paths::{Env, RuntimeLayout};
use crate::runtime::RuntimeError;
use crate::signals;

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

    let connection = config.connection.clone();
    let request = ConnectRequest {
        adb_path: args.adb_path.unwrap_or(connection.adb_path),
        address: args.address.unwrap_or(connection.address),
        config_name: args.config_name.unwrap_or(connection.config_name),
        touch_mode: args.touch_mode.unwrap_or(connection.touch_mode),
    };
    let timeout = args.timeout.unwrap_or(connection.timeout);

    let mut session = spawn_session(&config, &layout)?;

    let follow = args.follow;
    let printer = Printer::new(args.json);

    let version = wait_for_ready(&session)?;
    status(follow, format!("core: {version}"));

    let ack = session
        .connect(request.clone(), timeout)
        .map_err(|_| AppError::Init("the core actor stopped".to_owned()))?;
    loop {
        match ack.recv_timeout(TICK) {
            Ok(result) => {
                result?;
                break;
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before connecting".to_owned(),
                }));
            }
        }
    }

    status(
        follow,
        format!(
            "connecting to {} (touch {}, timeout {:?})...",
            request.address, request.touch_mode, timeout
        ),
    );

    let device = wait_for_connection(&session, follow.then_some(&printer))?;
    status(follow, format!("connected:  {}", request.address));
    status(follow, format!("config:     {}", request.config_name));
    status(follow, format!("touch:      {}", request.touch_mode));
    if let Some(uuid) = device.uuid {
        status(follow, format!("uuid:       {uuid}"));
    }
    if let Some((width, height)) = device.resolution {
        status(follow, format!("resolution: {width}x{height}"));
    }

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

/// Open the core actor for the resolved runtime layout.
pub(crate) fn spawn_session(config: &Config, layout: &RuntimeLayout) -> Result<Session, AppError> {
    let lib_path = layout
        .core_lib()
        .ok_or_else(|| RuntimeError::MissingLibrary {
            root: layout.runtime_root.clone(),
            looked_for: join_paths(layout),
        })?;
    let resource_root = layout
        .resource_root()
        .ok_or_else(|| RuntimeError::MissingResource {
            root: layout.runtime_root.clone(),
        })?;
    let resource_parent = resource_root
        .parent()
        .unwrap_or(&layout.runtime_root)
        .to_path_buf();

    Ok(Session::spawn(Box::new(RealCoreFactory::new(CoreConfig {
        lib_path,
        resource_parent,
        user_dir: layout.user_dir(),
        cpu_ocr: config.core.cpu_ocr,
        kill_adb_on_exit: config.connection.kill_adb_on_exit,
    }))))
}

fn status(follow: bool, line: impl std::fmt::Display) {
    if follow {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

pub(crate) fn wait_for_ready(session: &Session) -> Result<String, AppError> {
    loop {
        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::Ready { version }) => return Ok(version),
            Ok(SessionEvent::InitFailed { reason }) => return Err(AppError::Init(reason)),
            Ok(_) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Init(
                    "the core actor stopped during initialization".to_owned(),
                ));
            }
        }
    }
}

pub(crate) fn wait_for_connection(
    session: &Session,
    printer: Option<&Printer>,
) -> Result<maa::DeviceInfo, AppError> {
    loop {
        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::State(ConnectState::Connected { device })) => return Ok(device),
            Ok(SessionEvent::State(ConnectState::Failed { reason })) => {
                return Err(AppError::Connect(reason));
            }
            Ok(SessionEvent::State(_)) => continue,
            Ok(SessionEvent::Core(event)) => {
                if let Some(printer) = printer {
                    printer.print(&event).map_err(AppError::Events)?;
                }
                continue;
            }
            Ok(SessionEvent::Closed) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before connecting".to_owned(),
                }));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Connect(ConnectFailure::CoreFailed {
                    detail: "the core actor stopped before connecting".to_owned(),
                }));
            }
            Ok(_) => continue,
        }
    }
}

fn save_screenshot(session: &Session, path: &PathBuf, follow: bool) -> Result<(), AppError> {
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

    status(
        follow,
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

fn join_paths(layout: &RuntimeLayout) -> String {
    layout
        .core_lib_candidates()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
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
}
