//! Shared session bootstrap for `connect` and `run`.
//!
//! Both commands resolve the same connection request, start the actor, wait
//! for `Ready`, ask for `AsstAsyncConnect`, and wait for `Connected` (or a
//! classified failure). Keeping that sequence in one place means the two
//! commands cannot drift in their status lines or interrupt handling.

use std::time::Duration;

use maa::{
    ConnectFailure, ConnectRequest, ConnectState, CoreConfig, DeviceInfo, RealCoreFactory, Session,
    SessionEvent,
};

use crate::AppError;
use crate::cli::{ConnectArgs, RunArgs};
use crate::config::{Config, ConnectionConfig};
use crate::events::EventPrinter;
use crate::paths::RuntimeLayout;
use crate::runtime::RuntimeError;
use crate::signals;

/// How often a blocking wait wakes up to notice Ctrl-C / SIGTERM.
const TICK: Duration = Duration::from_millis(100);

/// Connection overrides from the command line; `None` means "take it from
/// `config.json`".
#[derive(Debug, Clone, Default)]
pub(crate) struct Overrides {
    address: Option<String>,
    adb_path: Option<String>,
    config_name: Option<String>,
    touch_mode: Option<maa::TouchMode>,
    timeout: Option<Duration>,
}

impl From<&ConnectArgs> for Overrides {
    fn from(args: &ConnectArgs) -> Self {
        Self {
            address: args.address.clone(),
            adb_path: args.adb_path.clone(),
            config_name: args.config_name.clone(),
            touch_mode: args.touch_mode,
            timeout: args.timeout,
        }
    }
}

impl From<&RunArgs> for Overrides {
    fn from(args: &RunArgs) -> Self {
        Self {
            address: args.address.clone(),
            adb_path: args.adb_path.clone(),
            config_name: args.config_name.clone(),
            touch_mode: args.touch_mode,
            timeout: args.timeout,
        }
    }
}

impl Overrides {
    pub(crate) fn resolve(self, connection: &ConnectionConfig) -> (ConnectRequest, Duration) {
        (
            ConnectRequest {
                adb_path: self.adb_path.unwrap_or(connection.adb_path.clone()),
                address: self.address.unwrap_or(connection.address.clone()),
                config_name: self.config_name.unwrap_or(connection.config_name.clone()),
                touch_mode: self.touch_mode.unwrap_or(connection.touch_mode),
            },
            self.timeout.unwrap_or(connection.timeout),
        )
    }
}

/// A connected actor, ready for a screenshot, event following or tasks.
pub(crate) struct Started {
    pub session: Session,
}

pub(crate) fn start(
    config: &Config,
    layout: &RuntimeLayout,
    request: &ConnectRequest,
    timeout: Duration,
    printer: Option<&EventPrinter>,
    as_json: bool,
) -> Result<Started, AppError> {
    let session = spawn_session(config, layout)?;

    let version = wait_for_ready(&session)?;
    status(as_json, format!("core: {version}"));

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
        as_json,
        format!(
            "connecting to {} (touch {}, timeout {:?})...",
            request.address, request.touch_mode, timeout
        ),
    );

    let device = wait_for_connection(&session, printer)?;
    status(as_json, format!("connected:  {}", request.address));
    status(as_json, format!("config:     {}", request.config_name));
    status(as_json, format!("touch:      {}", request.touch_mode));
    if let Some(uuid) = &device.uuid {
        status(as_json, format!("uuid:       {uuid}"));
    }
    if let Some((width, height)) = device.resolution {
        status(as_json, format!("resolution: {width}x{height}"));
    }

    // The caller owns the session from here; dropping it runs `shutdown`.
    let _ = &device;
    Ok(Started { session })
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

/// Status lines go to stderr when stdout must stay parseable (`--json` or a
/// followed connection).
pub(crate) fn status(as_json: bool, line: impl std::fmt::Display) {
    if as_json {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

fn wait_for_ready(session: &Session) -> Result<String, AppError> {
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

fn wait_for_connection(
    session: &Session,
    printer: Option<&EventPrinter>,
) -> Result<DeviceInfo, AppError> {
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

fn join_paths(layout: &RuntimeLayout) -> String {
    layout
        .core_lib_candidates()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}
