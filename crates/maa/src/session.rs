//! The core actor: one thread owns every MaaCore handle.
//!
//! Callers (the CLI today, GPUI later) never touch MaaCore directly. They
//! enqueue commands on a `crossbeam-channel` and observe state changes on an
//! event channel, so no core call — connect, screenshot, shutdown — can block
//! the caller.
//!
//! Connection uses MaaCore's non-blocking `AsstAsyncConnect`. The actor drives
//! `Idle → Connecting { call_id, deadline } → Connected | Failed { reason }`,
//! polling `AsstConnected()` every [`POLL_INTERVAL`] as a fallback for missed
//! callbacks and failing once the deadline passes.

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::assistant::Assistant;
use crate::events::{
    CoreEvent, DEFAULT_EVENT_CAPACITY, EventKind, EventReceiver, EventSender, event_bus,
};
use crate::task::TaskSpec;
use crate::{Core, TouchMode};
use crossbeam_channel::{self as channel, Receiver, RecvTimeoutError, Sender, unbounded};

/// Default connection timeout when a caller does not set one.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How often `AsstConnected()` is polled while connecting and while a task
/// chain is running (the runtime device-loss check).
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How often the actor drains callback messages when nothing else is due.
pub const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How long the actor waits for `AsstGetImage` to produce a frame.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Bound on the `adb devices` preflight so a wedged adb cannot hang the actor.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One connection attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectRequest {
    pub adb_path: String,
    pub address: String,
    pub config_name: String,
    pub touch_mode: TouchMode,
}

impl ConnectRequest {
    /// Build a request from config defaults.
    pub fn new(
        adb_path: impl Into<String>,
        address: impl Into<String>,
        config_name: impl Into<String>,
        touch_mode: TouchMode,
    ) -> Self {
        Self {
            adb_path: adb_path.into(),
            address: address.into(),
            config_name: config_name.into(),
            touch_mode,
        }
    }
}

/// Device details learned from core callbacks after a connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub uuid: Option<String>,
    pub resolution: Option<(u32, u32)>,
}

/// The connection state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectState {
    Idle,
    Connecting { call_id: i32, deadline: Instant },
    Connected { device: DeviceInfo },
    Failed { reason: ConnectFailure },
}

/// Why a connection attempt did not reach `Connected`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectFailure {
    #[error("adb not found: {adb_path}")]
    AdbNotFound { adb_path: String },

    #[error("device {address} is unauthorized; accept the USB debugging prompt")]
    DeviceUnauthorized { address: String },

    #[error("device {address} is offline")]
    DeviceOffline { address: String },

    #[error("device {address} was not found by adb")]
    DeviceNotFound { address: String },

    #[error("device {address} is not ready: {detail}")]
    DeviceNotReady { address: String, detail: String },

    #[error("cannot reach {address}: adb did not connect ({detail})")]
    AddressUnreachable { address: String, detail: String },

    #[error("connection config `{name}` was not found in the runtime resources")]
    ConfigNotFound { name: String },

    #[error("connect timed out after {after:?}")]
    Timeout { after: Duration },

    #[error("cannot set touch mode {mode}: {reason}")]
    TouchModeUnavailable { mode: TouchMode, reason: String },

    #[error("MaaCore rejected the connection request: {reason}")]
    CoreRejected { reason: String },

    #[error("connection failed: {detail}")]
    CoreFailed { detail: String },

    #[error("设备掉线: {address} 连接已中断")]
    DeviceLost { address: String },

    #[error("a connection attempt is already in progress")]
    AlreadyConnecting,
}

impl ConnectFailure {
    /// Short actionable hint shown by the CLI as `next:`.
    pub fn next_step(&self) -> &'static str {
        match self {
            Self::AdbNotFound { .. } => {
                "install android-tools (adb), or pass --adb-path /path/to/adb (or set connection.adb_path)"
            }
            Self::DeviceUnauthorized { .. } => {
                "accept the USB debugging prompt on the device, then retry"
            }
            Self::DeviceOffline { .. } => {
                "restart adb (`adb kill-server`) or the emulator, then retry"
            }
            Self::DeviceNotFound { .. } => {
                "check `adb devices`; for an emulator use its serial, otherwise use host:port"
            }
            Self::DeviceNotReady { .. } => {
                "check `adb devices` and authorize USB debugging, then retry"
            }
            Self::AddressUnreachable { .. } => "start the emulator or fix the address, then retry",
            Self::ConfigNotFound { .. } => {
                "use a config from the runtime's resource/config.json, usually General"
            }
            Self::Timeout { .. } => "raise --timeout, or check that adb and the device respond",
            Self::TouchModeUnavailable { .. } => {
                "retry with --touch-mode adb (or maatouch) if the device lacks minitouch"
            }
            Self::CoreRejected { .. } | Self::CoreFailed { .. } => {
                "see the MaaCore log under <data>/user/debug/asst.log"
            }
            Self::DeviceLost { .. } => {
                "check that the emulator or device is still connected, then rerun the command"
            }
            Self::AlreadyConnecting => "wait for the current attempt to finish",
        }
    }
}

/// Why a screenshot could not be returned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    #[error("not connected")]
    NotConnected,

    #[error("a screenshot is already in progress")]
    Busy,

    #[error("screenshot timed out after {after:?}")]
    Timeout { after: Duration },

    #[error("screenshot failed: {reason}")]
    Core { reason: String },
}

/// Why a task chain could not be appended, started or stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaskError {
    #[error("not connected; connect to a device before running tasks")]
    NotConnected,

    #[error("a task chain is already running")]
    AlreadyRunning,

    #[error("{0}")]
    Invalid(#[from] crate::task::TaskSpecError),

    #[error("MaaCore rejected the {task} task (AsstAppendTask returned 0) with params {params}")]
    AppendRejected { task: &'static str, params: String },

    #[error("MaaCore rejected AsstStart: {reason}")]
    StartRejected { reason: String },

    #[error("MaaCore rejected AsstStop: {reason}")]
    StopRejected { reason: String },

    #[error("MaaCore call failed: {0}")]
    Core(String),
}

/// Acknowledgement that the task chain was appended and started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStarted {
    pub task_ids: Vec<i32>,
}

/// Terminal result of one `run` task chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// MaaCore sent `AllTasksCompleted` and no task chain failed.
    Completed { task_ids: Vec<i32> },
    /// At least one task chain reported an error.
    Failed {
        task_ids: Vec<i32>,
        reasons: Vec<String>,
    },
    /// `AsstStop` stopped the chain (normally after Ctrl-C).
    Stopped { task_ids: Vec<i32> },
    /// `AsstConnected` reported the device gone while the chain was running.
    /// The actor has already called `AsstStop`; the caller should exit with a
    /// connection failure instead of a task failure.
    Disconnected { task_ids: Vec<i32> },
}

/// Events produced by the actor, in order.
#[derive(Debug)]
pub enum SessionEvent {
    /// The core library and resources are loaded.
    Ready { version: String },
    /// The actor could not load the core or its resources.
    InitFailed { reason: String },
    /// Every state-machine transition is reported here.
    State(ConnectState),
    /// One core callback, in the order MaaCore emitted it. Sub-task events
    /// may be preceded by an `Overflow` when the callback queue was full.
    Core(CoreEvent),
    /// The task chain reached a terminal state. Sent once, after every core
    /// event that belongs to the run has been forwarded.
    Run(RunOutcome),
    /// The actor thread has stopped; no further events arrive.
    Closed,
}

/// The MaaCore operations the actor drives.
///
/// Implemented by [`RealCore`] in production and by a fake in tests; the actor
/// itself never calls MaaCore directly.
pub trait CoreApi {
    fn version(&self) -> String;

    /// Best-effort, non-mutating check that can fail fast with a readable
    /// reason (adb missing, device unauthorized, serial not present).
    fn probe(&mut self, _request: &ConnectRequest) -> Result<(), ConnectFailure> {
        Ok(())
    }

    fn set_touch_mode(&mut self, mode: TouchMode) -> Result<(), String>;

    /// Queue `AsstAsyncConnect`; returns its call id without waiting.
    fn async_connect(&mut self, request: &ConnectRequest) -> Result<i32, String>;

    /// `AsstConnected()`.
    fn connected(&mut self) -> bool;

    /// `AsstAppendTask`; returns the task id (always > 0) or a readable error.
    fn append_task(&mut self, task: &TaskSpec) -> Result<i32, String>;

    /// `AsstStart`.
    fn start(&mut self) -> Result<(), String>;

    /// `AsstStop`.
    fn stop(&mut self) -> Result<(), String>;

    /// Drain callback messages, classified and in callback order.
    fn take_events(&mut self) -> Vec<CoreEvent> {
        Vec::new()
    }

    /// Return a terminal connection failure noticed while draining callbacks.
    fn take_connection_failure(&mut self) -> Option<ConnectFailure> {
        None
    }

    /// Latest PNG frame, or `None` when the cache is still empty.
    fn take_image(&mut self) -> Result<Option<Vec<u8>>, String>;

    fn device_info(&mut self) -> DeviceInfo {
        DeviceInfo::default()
    }
}

/// Opens a [`CoreApi`] on the actor thread.
pub trait CoreFactory: Send + 'static {
    fn open(self: Box<Self>) -> Result<Box<dyn CoreApi>, String>;
}

/// Where [`RealCoreFactory`] loads the core from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreConfig {
    /// `libMaaCore.so`
    pub lib_path: PathBuf,
    /// Directory passed to `AsstLoadResource` (the parent of `resource/`).
    pub resource_parent: PathBuf,
    /// Directory passed to `AsstSetUserDir`.
    pub user_dir: PathBuf,
    /// `AsstSetStaticOption(CpuOCR)`: run OCR on the CPU. Must be set after
    /// `AsstSetUserDir` and before `AsstLoadResource`.
    pub cpu_ocr: bool,
    /// `AsstInstanceOptionKey::KillAdbOnExit`: let MaaCore stop the adb server
    /// when the assistant is destroyed.
    pub kill_adb_on_exit: bool,
}

/// Production factory: dlopen MaaCore and create one assistant.
pub struct RealCoreFactory {
    config: CoreConfig,
}

impl RealCoreFactory {
    pub fn new(config: CoreConfig) -> Self {
        Self { config }
    }
}

impl CoreFactory for RealCoreFactory {
    fn open(self: Box<Self>) -> Result<Box<dyn CoreApi>, String> {
        RealCore::open(self.config).map(|core| Box::new(core) as Box<dyn CoreApi>)
    }
}

/// The caller-side handle to the core actor.
pub struct Session {
    commands: Sender<ActorCommand>,
    events: Receiver<SessionEvent>,
    state: Arc<RwLock<ConnectState>>,
    join: Option<JoinHandle<()>>,
}

impl Session {
    /// Spawn the actor thread. Returns immediately; wait for
    /// [`SessionEvent::Ready`] (or `InitFailed`) before sending commands.
    pub fn spawn(factory: Box<dyn CoreFactory>) -> Self {
        let (command_sender, command_receiver) = unbounded();
        let (event_sender, event_receiver) = channel::bounded(DEFAULT_EVENT_CAPACITY);
        let state = Arc::new(RwLock::new(ConnectState::Idle));
        let actor_state = Arc::clone(&state);

        let join = thread::Builder::new()
            .name("maa-core-actor".to_owned())
            .spawn(move || run_actor(factory, command_receiver, event_sender, actor_state))
            .expect("failed to spawn the MaaCore actor thread");

        Self {
            commands: command_sender,
            events: event_receiver,
            state,
            join: Some(join),
        }
    }

    pub fn events(&self) -> &Receiver<SessionEvent> {
        &self.events
    }

    /// Current state snapshot, safe to read from the UI thread.
    pub fn state(&self) -> ConnectState {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Queue a connection attempt. The returned receiver carries only the
    /// accept/reject acknowledgement; the outcome arrives as a state event.
    pub fn connect(
        &self,
        request: ConnectRequest,
        timeout: Duration,
    ) -> Result<Receiver<Result<(), ConnectFailure>>, SessionClosed> {
        let (ack, result) = channel::bounded(1);
        self.commands
            .send(ActorCommand::Connect {
                request,
                timeout,
                ack,
            })
            .map_err(|_| SessionClosed)?;
        Ok(result)
    }

    /// Ask for one PNG frame. Fails fast when not connected.
    pub fn capture(&self) -> Result<Receiver<Result<Vec<u8>, CaptureError>>, SessionClosed> {
        let (reply, result) = channel::bounded(1);
        self.commands
            .send(ActorCommand::Capture { reply })
            .map_err(|_| SessionClosed)?;
        Ok(result)
    }

    /// Append and start a task chain. The reply carries the MaaCore task ids;
    /// progress and the terminal outcome arrive as [`SessionEvent::Core`] and
    /// [`SessionEvent::Run`].
    pub fn run(
        &self,
        tasks: Vec<TaskSpec>,
    ) -> Result<Receiver<Result<RunStarted, TaskError>>, SessionClosed> {
        let (reply, result) = channel::bounded(1);
        self.commands
            .send(ActorCommand::Run { tasks, reply })
            .map_err(|_| SessionClosed)?;
        Ok(result)
    }

    /// Ask MaaCore to stop the running task chain. Acknowledges `AsstStop`;
    /// the terminal [`SessionEvent::Run`] follows from the core callbacks.
    pub fn stop(&self) -> Result<Receiver<Result<(), TaskError>>, SessionClosed> {
        let (reply, result) = channel::bounded(1);
        self.commands
            .send(ActorCommand::Stop { reply })
            .map_err(|_| SessionClosed)?;
        Ok(result)
    }

    /// Stop the actor and wait for `AsstDestroy` to finish.
    ///
    /// This is the only orderly teardown path: the actor thread owns the
    /// MaaCore assistant, so joining it guarantees `AsstDestroy` has joined
    /// the core's callback thread, released the callback object and then
    /// released the library guard. The mapping itself stays loaded for the
    /// process lifetime (see [`Core`]).
    ///
    /// The event receiver is closed first so an actor blocked in
    /// `events.send()` on a slow caller cannot deadlock the join.
    pub fn shutdown(&mut self) {
        let _ = self.commands.send(ActorCommand::Shutdown);
        self.close_events();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    /// Stop the actor, joining its teardown.
    ///
    /// Joining is what runs `AsstDestroy` and therefore joins MaaCore's own
    /// callback thread. The library itself is never unloaded ([`Core::load`]
    /// refuses to replace a still-loaded library), so a late callback cannot
    /// run into unmapped code. Use it only when the process is about to exit
    /// (a forced Ctrl-C or a stuck stop).
    pub fn abort(&mut self) {
        self.shutdown();
    }

    fn close_events(&mut self) {
        let (sender, receiver) = channel::bounded(1);
        drop(sender);
        // Dropping the previous receiver makes a blocked `send` in the actor
        // return immediately instead of waiting for a caller that is gone.
        self.events = receiver;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Capture the live adb children that run a MaaTouch/minitouch backend.
///
/// The touch backends run `adb shell ...` in an interactive shell. MaaCore
/// kills that child on release but never calls `waitpid`, so a long-lived
/// process accumulates one `<defunct>` `adb` per connection. Only children
/// whose command line mentions a touch backend are touched, so a concurrent
/// `Command` waiting for its own adb child is not disturbed.
fn touch_adb_pids() -> Vec<i32> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };

    let mut pids = Vec::new();
    for task in tasks.flatten() {
        let Ok(children) = std::fs::read_to_string(task.path().join("children")) else {
            continue;
        };
        for raw in children.split_whitespace() {
            let Ok(pid) = raw.parse::<i32>() else {
                continue;
            };
            let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            if cmdline
                .split(|byte| *byte == 0)
                .any(|arg| arg.windows(8).any(|window| window == b"MaaTouch"))
                || cmdline
                    .split(|byte| *byte == 0)
                    .any(|arg| arg.windows(9).any(|window| window == b"minitouch"))
            {
                pids.push(pid);
            }
        }
    }
    pids
}

/// Stop and reap the adb children captured for this session.
fn terminate_pids(pids: &[i32]) {
    for pid in pids {
        // SAFETY: `pid` was a direct child of this process. Reaping with
        // WNOHANG first proves it is still our child, so a recycled pid is
        // never signalled.
        let status = unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
        if status == 0 {
            // The child is still alive and is ours; ask it to exit.
            unsafe {
                libc::kill(*pid, libc::SIGTERM);
            }
        }
    }

    for pid in pids {
        let mut reaped = false;
        for _ in 0..100 {
            // SAFETY: `pid` is our child; WNOHANG cannot block.
            let result = unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
            if result == *pid || result == -1 {
                reaped = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !reaped {
            // SAFETY: the child did not exit within the grace period; SIGKILL
            // cannot be ignored, and the blocking wait releases the pid.
            unsafe {
                libc::kill(*pid, libc::SIGKILL);
                libc::waitpid(*pid, std::ptr::null_mut(), 0);
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the MaaCore session is closed")]
pub struct SessionClosed;
enum ActorCommand {
    Connect {
        request: ConnectRequest,
        timeout: Duration,
        ack: Sender<Result<(), ConnectFailure>>,
    },
    Capture {
        reply: Sender<Result<Vec<u8>, CaptureError>>,
    },
    Run {
        tasks: Vec<TaskSpec>,
        reply: Sender<Result<RunStarted, TaskError>>,
    },
    Stop {
        reply: Sender<Result<(), TaskError>>,
    },
    Shutdown,
}

struct PendingCapture {
    reply: Sender<Result<Vec<u8>, CaptureError>>,
    deadline: Instant,
}

/// Task-chain state the actor tracks between callbacks.
struct PendingRun {
    task_ids: Vec<i32>,
    failures: Vec<String>,
    last_subtask_error: Option<(String, String)>,
    stopping: bool,
    started_at: Instant,
}

struct Actor {
    api: Box<dyn CoreApi>,
    commands: Receiver<ActorCommand>,
    events: Sender<SessionEvent>,
    state: Arc<RwLock<ConnectState>>,
    pending_capture: Option<PendingCapture>,
    pending_run: Option<PendingRun>,
    connect_timeout: Duration,
    /// Address of the current connection, used in a device-lost report.
    address: Option<String>,
    /// When the next `AsstConnected` check is due while a chain runs.
    next_connection_check: Option<Instant>,
    /// Touch-backend adb children of the current connection, captured while
    /// alive so they can be reaped even after MaaCore kills them without
    /// waiting.
    touch_adb_pids: Vec<i32>,
}

fn run_actor(
    factory: Box<dyn CoreFactory>,
    commands: Receiver<ActorCommand>,
    events: Sender<SessionEvent>,
    state: Arc<RwLock<ConnectState>>,
) {
    let api = match factory.open() {
        Ok(api) => api,
        Err(reason) => {
            let _ = events.send(SessionEvent::InitFailed { reason });
            let _ = events.send(SessionEvent::Closed);
            return;
        }
    };

    let _ = events.send(SessionEvent::Ready {
        version: api.version(),
    });

    let actor = Actor {
        api,
        commands,
        events,
        state,
        pending_capture: None,
        pending_run: None,
        connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        address: None,
        next_connection_check: None,
        touch_adb_pids: Vec::new(),
    };
    actor.run();
}

impl Actor {
    fn run(mut self) {
        self.set_state(ConnectState::Idle);

        loop {
            let now = Instant::now();
            match self.commands.recv_timeout(self.wait_time(now)) {
                Ok(ActorCommand::Shutdown) => break,
                Ok(ActorCommand::Connect {
                    request,
                    timeout,
                    ack,
                }) => self.connect(request, timeout, ack),
                Ok(ActorCommand::Capture { reply }) => self.capture(reply),
                Ok(ActorCommand::Run { tasks, reply }) => self.run_tasks(tasks, reply),
                Ok(ActorCommand::Stop { reply }) => self.stop_tasks(reply),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick(Instant::now());
        }

        if self.pending_run.is_some() {
            let _ = self.api.stop();
        }
        if let Some(pending) = self.pending_capture.take() {
            let _ = pending.reply.send(Err(CaptureError::Core {
                reason: "session closed".to_owned(),
            }));
        }
        self.set_state(ConnectState::Idle);
        let _ = self.events.send(SessionEvent::Closed);
        terminate_pids(&std::mem::take(&mut self.touch_adb_pids));
    }

    fn connect(
        &mut self,
        request: ConnectRequest,
        timeout: Duration,
        ack: Sender<Result<(), ConnectFailure>>,
    ) {
        if matches!(self.state(), ConnectState::Connecting { .. }) {
            let _ = ack.send(Err(ConnectFailure::AlreadyConnecting));
            return;
        }

        self.cancel_capture(CaptureError::Core {
            reason: "another connection attempt started".to_owned(),
        });
        self.address = Some(request.address.clone());

        if let Err(reason) = self.api.probe(&request) {
            self.fail(reason.clone());
            let _ = ack.send(Err(reason));
            return;
        }

        if let Err(reason) = self.api.set_touch_mode(request.touch_mode) {
            let failure = ConnectFailure::TouchModeUnavailable {
                mode: request.touch_mode,
                reason,
            };
            self.fail(failure.clone());
            let _ = ack.send(Err(failure));
            return;
        }

        self.connect_timeout = timeout;
        match self.api.async_connect(&request) {
            Ok(call_id) => {
                self.set_state(ConnectState::Connecting {
                    call_id,
                    deadline: Instant::now() + timeout,
                });
                let _ = ack.send(Ok(()));
            }
            Err(reason) => {
                let failure = ConnectFailure::CoreRejected { reason };
                self.fail(failure.clone());
                let _ = ack.send(Err(failure));
            }
        }
    }

    fn capture(&mut self, reply: Sender<Result<Vec<u8>, CaptureError>>) {
        if !matches!(self.state(), ConnectState::Connected { .. }) {
            let _ = reply.send(Err(CaptureError::NotConnected));
            return;
        }
        if self.pending_capture.is_some() {
            let _ = reply.send(Err(CaptureError::Busy));
            return;
        }

        // The frame captured during connection is already in MaaCore's
        // cache; `take_image` on the next tick reads it without asking the
        // core for another screencap.
        self.pending_capture = Some(PendingCapture {
            reply,
            deadline: Instant::now() + CAPTURE_TIMEOUT,
        });
    }

    /// Validate, append every task, then start the chain in one command so the
    /// caller cannot observe a half-appended queue.
    fn run_tasks(&mut self, tasks: Vec<TaskSpec>, reply: Sender<Result<RunStarted, TaskError>>) {
        if !matches!(self.state(), ConnectState::Connected { .. }) {
            let _ = reply.send(Err(TaskError::NotConnected));
            return;
        }
        if self.pending_run.is_some() {
            let _ = reply.send(Err(TaskError::AlreadyRunning));
            return;
        }
        if tasks.is_empty() {
            let _ = reply.send(Err(TaskError::Core(
                "no tasks were given; pass at least one --task".to_owned(),
            )));
            return;
        }

        // Defence in depth: the CLI validates too, but no invalid spec may
        // reach AsstAppendTask.
        if let Err(error) = tasks.iter().try_for_each(TaskSpec::validate) {
            let _ = reply.send(Err(TaskError::Invalid(error)));
            return;
        }

        let mut task_ids = Vec::with_capacity(tasks.len());
        for task in &tasks {
            match self.api.append_task(task) {
                Ok(task_id) => task_ids.push(task_id),
                Err(_) => {
                    let _ = reply.send(Err(TaskError::AppendRejected {
                        task: task.task_type().as_str(),
                        params: task.params(),
                    }));
                    return;
                }
            }
        }

        if let Err(reason) = self.api.start() {
            // AsstStart only fails when the queue cannot run; drop whatever
            // was appended so the next attempt starts from a clean queue.
            let _ = self.api.stop();
            let _ = reply.send(Err(TaskError::StartRejected { reason }));
            return;
        }

        self.pending_run = Some(PendingRun {
            task_ids: task_ids.clone(),
            failures: Vec::new(),
            last_subtask_error: None,
            stopping: false,
            started_at: Instant::now(),
        });
        self.next_connection_check = Some(Instant::now() + POLL_INTERVAL);
        let _ = reply.send(Ok(RunStarted { task_ids }));
    }

    fn stop_tasks(&mut self, reply: Sender<Result<(), TaskError>>) {
        let Some(run) = self.pending_run.as_mut() else {
            // Ctrl-C can race with AllTasksCompleted; nothing to stop is fine.
            let _ = reply.send(Ok(()));
            return;
        };

        run.stopping = true;
        match self.api.stop() {
            Ok(()) => {
                let _ = reply.send(Ok(()));
            }
            Err(reason) => {
                let _ = reply.send(Err(TaskError::StopRejected { reason }));
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        self.poll_events();

        if let ConnectState::Connecting { deadline, .. } = self.state() {
            if let Some(reason) = self.api.take_connection_failure() {
                self.fail(reason);
            } else if self.api.connected() {
                // A reconnect has already released the previous MaaTouch
                // shell; reap it and remember the new one while it is alive.
                terminate_pids(&std::mem::take(&mut self.touch_adb_pids));
                self.touch_adb_pids = touch_adb_pids();
                let device = self.api.device_info();
                self.set_state(ConnectState::Connected { device });
            } else if now >= deadline {
                self.fail(ConnectFailure::Timeout {
                    after: self.connect_timeout,
                });
            }
        }

        self.check_connection(now);
        self.poll_capture(now);
    }

    /// While a task chain runs, ask the core every [`POLL_INTERVAL`] whether
    /// the device is still connected; a lost device stops the chain.
    fn check_connection(&mut self, now: Instant) {
        if self.pending_run.is_none() || !matches!(self.state(), ConnectState::Connected { .. }) {
            return;
        }
        let Some(due) = self.next_connection_check else {
            return;
        };
        if now < due {
            return;
        }
        self.next_connection_check = Some(now + POLL_INTERVAL);

        if !self.api.connected() {
            self.lose_device();
        }
    }

    fn lose_device(&mut self) {
        let Some(run) = self.pending_run.take() else {
            return;
        };
        let address = self.address.clone().unwrap_or_else(|| "device".to_owned());
        self.next_connection_check = None;
        self.cancel_capture(CaptureError::Core {
            reason: "device disconnected".to_owned(),
        });

        // Report the state before `AsstStop`: the CLI prints the drop reason
        // as soon as it sees this event, while the core may still be busy
        // unwinding its own adb calls.
        self.set_state(ConnectState::Failed {
            reason: ConnectFailure::DeviceLost { address },
        });
        let _ = self.api.stop();
        let _ = self
            .events
            .send(SessionEvent::Run(RunOutcome::Disconnected {
                task_ids: run.task_ids,
            }));
    }

    /// Forward every callback message the core produced since the last tick.
    fn poll_events(&mut self) {
        let events = self.api.take_events();
        let mut outcome = None;

        for event in events {
            if let Some(run) = self.pending_run.as_mut() {
                observe_run(run, &event, &mut outcome);
            }

            // A slow caller blocks here on purpose: that is the signal for the
            // callback queue to start dropping sub-tasks, instead of hiding
            // the backlog in an unbounded channel.
            let _ = self.events.send(SessionEvent::Core(event));
        }

        if let Some(outcome) = outcome {
            self.pending_run = None;
            let _ = self.events.send(SessionEvent::Run(outcome));
        }
    }

    fn poll_capture(&mut self, now: Instant) {
        let Some(pending) = self.pending_capture.take() else {
            return;
        };

        match self.api.take_image() {
            Ok(Some(png)) if !png.is_empty() => {
                let _ = pending.reply.send(Ok(png));
            }
            Ok(_) if now >= pending.deadline => {
                let _ = pending.reply.send(Err(CaptureError::Timeout {
                    after: CAPTURE_TIMEOUT,
                }));
            }
            Ok(_) => self.pending_capture = Some(pending),
            Err(reason) => {
                let _ = pending.reply.send(Err(CaptureError::Core { reason }));
            }
        }
    }

    fn cancel_capture(&mut self, reason: CaptureError) {
        if let Some(pending) = self.pending_capture.take() {
            let _ = pending.reply.send(Err(reason));
        }
    }

    fn fail(&mut self, reason: ConnectFailure) {
        self.cancel_capture(CaptureError::NotConnected);
        self.set_state(ConnectState::Failed { reason });
    }

    fn state(&self) -> ConnectState {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_state(&self, state: ConnectState) {
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state.clone();
        let _ = self.events.send(SessionEvent::State(state));
    }

    /// How long the actor may sleep before the next thing is due.
    fn wait_time(&self, now: Instant) -> Duration {
        let mut wait = Duration::from_secs(3600);

        if let ConnectState::Connecting { deadline, .. } = self.state() {
            wait = wait.min(deadline.saturating_duration_since(now).min(POLL_INTERVAL));
        }
        if let Some(pending) = &self.pending_capture {
            wait = wait.min(
                pending
                    .deadline
                    .saturating_duration_since(now)
                    .min(CAPTURE_POLL_INTERVAL),
            );
        }
        if self.pending_run.is_some()
            && let Some(due) = self.next_connection_check
        {
            wait = wait.min(due.saturating_duration_since(now));
        }
        wait = wait.min(EVENT_POLL_INTERVAL);

        wait.max(Duration::from_millis(1))
    }
}

/// Fold one core callback into the pending task chain state.
fn observe_run(run: &mut PendingRun, event: &CoreEvent, outcome: &mut Option<RunOutcome>) {
    // The first terminal event wins: a stop requested while the core was
    // finishing must not be turned into `Completed` by a late
    // `AllTasksCompleted` (or vice versa).
    if outcome.is_some() {
        return;
    }

    match event.kind {
        EventKind::SubTask if event.msg_id == crate::events::SUB_TASK_ERROR => {
            // SubTaskError: the most useful text is the failed node and the
            // optional why (MaaCore only sends why for some nodes). Prefer
            // `details.task` (the resource task, e.g. `StartUpBegin`) over
            // `subtask` (the C++ class, usually `ProcessTask`).
            let subtask = subtask_name(event);
            if !subtask.is_empty() || !event.why.is_empty() {
                run.last_subtask_error = Some((subtask, event.why.clone()));
            }
        }
        EventKind::TaskChain if event.msg_id == crate::events::TASK_CHAIN_ERROR => {
            run.failures.push(failure_reason(
                event,
                run.last_subtask_error.as_ref(),
                run.started_at.elapsed(),
            ));
            run.last_subtask_error = None;
        }
        EventKind::TaskChain if event.msg_id == crate::events::TASK_CHAIN_STOPPED => {
            // TaskChainStopped: a user stop, or the core tearing the queue
            // down after an exception (no AllTasksCompleted follows then).
            *outcome = Some(if run.stopping || run.failures.is_empty() {
                RunOutcome::Stopped {
                    task_ids: run.task_ids.clone(),
                }
            } else {
                RunOutcome::Failed {
                    task_ids: run.task_ids.clone(),
                    reasons: std::mem::take(&mut run.failures),
                }
            });
        }
        EventKind::AllTasksCompleted => {
            let task_ids = run.task_ids.clone();
            *outcome = Some(if run.failures.is_empty() {
                RunOutcome::Completed { task_ids }
            } else {
                RunOutcome::Failed {
                    task_ids,
                    reasons: std::mem::take(&mut run.failures),
                }
            });
        }
        _ => {}
    }
}

fn raw_str<'a>(event: &'a CoreEvent, name: &str) -> &'a str {
    event
        .raw
        .get(name)
        .and_then(|value| value.as_str())
        .unwrap_or_default()
}

/// The resource task that failed (`details.task`), falling back to the
/// C++ class name in `subtask`.
fn subtask_name(event: &CoreEvent) -> String {
    event
        .details
        .get("task")
        .and_then(|value| value.as_str())
        .or_else(|| event.raw.get("subtask").and_then(|value| value.as_str()))
        .unwrap_or_default()
        .to_owned()
}

/// Minimum wall-clock time before a `StartUp` failure without a core `why`
/// is described as a start-up timeout. MaaCore's own start-up timeout was
/// observed around 111 s; anything faster is a different failure.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(60);

/// Compose the failure line from what the core actually said.
///
/// A core-provided `why` (or `details.error`) always wins. The ticket's
/// "等待主界面超时" wording is only used for `StartUp` when the core gave no
/// reason *and* the chain really ran for at least [`STARTUP_TIMEOUT`].
fn failure_reason(
    event: &CoreEvent,
    last_subtask: Option<&(String, String)>,
    elapsed: Duration,
) -> String {
    let chain = raw_str(event, "taskchain");
    let chain = if chain.is_empty() { "任务链" } else { chain };

    let mut detail = event.why.clone();
    if detail.is_empty()
        && let Some(error) = event
            .raw
            .get("details")
            .and_then(|details| details.get("error"))
            .and_then(|error| error.as_str())
    {
        detail = error.to_owned();
    }

    if detail.is_empty() {
        if chain == "StartUp" && elapsed >= STARTUP_TIMEOUT {
            detail.push_str("等待主界面超时");
            if let Some((subtask, _)) = last_subtask.filter(|(subtask, _)| !subtask.is_empty()) {
                detail.push_str(&format!("（最后子任务: {subtask}）"));
            }
        } else if let Some((subtask, why)) = last_subtask {
            if !why.is_empty() {
                detail = format!("{subtask}: {why}");
            } else if !subtask.is_empty() {
                detail = format!("未能在时限内完成（最后子任务: {subtask}）");
            } else {
                detail.push_str("未能在时限内完成");
            }
        } else {
            detail.push_str("未能在时限内完成");
        }
    }

    format!("{chain}: {detail}")
}

// --- Real MaaCore adapter -------------------------------------------------

struct CallbackSink {
    sender: EventSender,
}

unsafe extern "C" fn on_core_message(msg_id: i32, details: *const c_char, userdata: *mut c_void) {
    if details.is_null() || userdata.is_null() {
        return;
    }

    // SAFETY: `userdata` points at the `CallbackSink` owned by `RealCore`,
    // which outlives the handle and therefore every callback.
    let sink = unsafe { &*(userdata as *const CallbackSink) };
    // SAFETY: MaaCore passes a NUL-terminated JSON string for the lifetime of
    // this call.
    let text = unsafe { CStr::from_ptr(details) }.to_string_lossy();

    // `send` never blocks the core thread; under backpressure it sacrifices
    // the oldest sub-task messages and reports the loss later as Overflow.
    sink.sender.send(CoreEvent::from_message(msg_id, &text));
}

struct RealCore {
    // `CoreResources` owns the destruction order: assistant, callback object,
    // library. The callback sink keeps `userdata` valid until `AsstDestroy`
    // has joined the core's callback thread.
    resources: CoreResources<Assistant, Box<CallbackSink>, Core>,
    events: EventReceiver,
    failure: Option<ConnectFailure>,
    request: Option<ConnectRequest>,
    device: DeviceInfo,
}

/// Three resources with a mandated teardown order.
///
/// `AsstDestroy` joins the core's callback thread and sends the final
/// `Destroyed` callback before it returns, so the callback object must still
/// be alive when the assistant drops. The library must stay loaded until both
/// are gone. `Drop` takes the fields in that order instead of relying on the
/// declaration order of the struct that embeds them.
struct CoreResources<A, S, C> {
    assistant: Option<A>,
    callback: Option<S>,
    library: Option<C>,
}

impl<A, S, C> Drop for CoreResources<A, S, C> {
    fn drop(&mut self) {
        drop(self.assistant.take());
        drop(self.callback.take());
        drop(self.library.take());
    }
}

impl RealCore {
    fn open(config: CoreConfig) -> Result<Self, String> {
        fs::create_dir_all(&config.user_dir).map_err(|error| {
            format!(
                "cannot create user directory {}: {error}",
                config.user_dir.display()
            )
        })?;

        let core = Core::load(&config.lib_path).map_err(|error| error.to_string())?;

        let user_dir = CString::new(config.user_dir.to_string_lossy().as_bytes())
            .map_err(|_| "user directory contains a NUL byte")?;
        // SAFETY: the core library is loaded; the path outlives the call.
        let ok = unsafe { maa_sys::binding::AsstSetUserDir(user_dir.as_ptr()) };
        if ok != 1 {
            return Err(format!(
                "AsstSetUserDir({}) returned {ok}",
                config.user_dir.display()
            ));
        }

        // `StaticOptionKey::CpuOCR` from MaaCore's `AsstTypes.h`. The C API
        // takes the value as a string; "1" means enabled. Static options must
        // be set after `AsstSetUserDir` and before `AsstLoadResource`.
        const STATIC_OPTION_CPU_OCR: i32 = 1;
        let cpu_ocr = if config.cpu_ocr { c"1" } else { c"0" };
        // SAFETY: the core library is loaded, and this runs before
        // `AsstLoadResource` as the core requires for static options.
        let ok = unsafe {
            maa_sys::binding::AsstSetStaticOption(STATIC_OPTION_CPU_OCR, cpu_ocr.as_ptr())
        };
        if ok != 1 {
            return Err(format!(
                "AsstSetStaticOption(CpuOCR, {}) returned {ok}",
                cpu_ocr.to_string_lossy()
            ));
        }

        let resource_parent = CString::new(config.resource_parent.to_string_lossy().as_bytes())
            .map_err(|_| "resource parent contains a NUL byte")?;
        // SAFETY: the core library is loaded and the path outlives the call.
        let ok = unsafe { maa_sys::binding::AsstLoadResource(resource_parent.as_ptr()) };
        if ok != 1 {
            return Err(format!(
                "AsstLoadResource({}) returned {ok}",
                config.resource_parent.display()
            ));
        }

        let (sender, events) = event_bus(DEFAULT_EVENT_CAPACITY);
        let sink = Box::new(CallbackSink { sender });
        let userdata = (&*sink as *const CallbackSink).cast_mut().cast::<c_void>();
        let assistant = Assistant::create(Some(on_core_message), userdata)?;
        assistant.set_kill_adb_on_exit(config.kill_adb_on_exit)?;

        // On an early return above, locals drop in reverse declaration order:
        // assistant, sink, core. That is the order `AsstDestroy` requires.
        let resources = CoreResources {
            assistant: Some(assistant),
            callback: Some(sink),
            library: Some(core),
        };

        Ok(Self {
            resources,
            events,
            failure: None,
            request: None,
            device: DeviceInfo::default(),
        })
    }

    fn assistant(&self) -> Result<&Assistant, String> {
        self.resources
            .assistant
            .as_ref()
            .ok_or_else(|| "assistant handle is gone".to_owned())
    }

    fn library(&self) -> &Core {
        self.resources
            .library
            .as_ref()
            .expect("the library guard lives until teardown")
    }

    fn drain_events(&mut self) -> Vec<CoreEvent> {
        let mut events = Vec::new();

        while let Ok(event) = self.events.try_recv() {
            self.absorb(&event);
            events.push(event);
        }

        events
    }

    /// Pull device details and connection failures out of a callback without
    /// altering the event itself.
    fn absorb(&mut self, event: &CoreEvent) {
        if event.kind != EventKind::Connection {
            return;
        }

        if let Some(uuid) = event
            .raw
            .get("uuid")
            .and_then(serde_json::Value::as_str)
            .filter(|uuid| !uuid.is_empty())
        {
            self.device.uuid = Some(uuid.to_owned());
        }

        let details = event.raw.get("details");
        let dimension = |name: &str| {
            details
                .and_then(|details| details.get(name))
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        };
        if let Some(resolution) = dimension("width").zip(dimension("height")) {
            self.device.resolution = Some(resolution);
        }

        if event.what == "ConnectFailed" && self.failure.is_none() {
            self.failure = Some(match &self.request {
                Some(request) => classify_failure(request, &event.why),
                None => ConnectFailure::CoreFailed {
                    detail: event.why.clone(),
                },
            });
        }
    }
}

impl CoreApi for RealCore {
    fn version(&self) -> String {
        self.library().version().to_owned()
    }

    fn probe(&mut self, request: &ConnectRequest) -> Result<(), ConnectFailure> {
        probe_device(request)
    }

    fn set_touch_mode(&mut self, mode: TouchMode) -> Result<(), String> {
        self.assistant()?.set_touch_mode(mode)
    }

    fn async_connect(&mut self, request: &ConnectRequest) -> Result<i32, String> {
        // Drop callbacks left over from a previous attempt so a stale failure
        // cannot end this one.
        let _ = self.drain_events();
        self.failure = None;
        self.request = Some(request.clone());
        self.device = DeviceInfo::default();

        self.assistant()?
            .async_connect(&request.adb_path, &request.address, &request.config_name)
    }

    fn connected(&mut self) -> bool {
        self.resources
            .assistant
            .as_ref()
            .map(Assistant::connected)
            .unwrap_or(false)
    }

    fn append_task(&mut self, task: &TaskSpec) -> Result<i32, String> {
        let params = task.params();
        self.assistant()?
            .append_task(task.task_type().as_str(), &params)
    }

    fn start(&mut self) -> Result<(), String> {
        self.assistant()?.start()
    }

    fn stop(&mut self) -> Result<(), String> {
        self.assistant()?.stop()
    }

    fn take_events(&mut self) -> Vec<CoreEvent> {
        self.drain_events()
    }

    fn take_connection_failure(&mut self) -> Option<ConnectFailure> {
        self.failure.take()
    }

    fn take_image(&mut self) -> Result<Option<Vec<u8>>, String> {
        self.assistant()?.image()
    }

    fn device_info(&mut self) -> DeviceInfo {
        self.device.clone()
    }
}

// --- Fast preflight checks ------------------------------------------------

fn probe_device(request: &ConnectRequest) -> Result<(), ConnectFailure> {
    let adb = find_adb(&request.adb_path).ok_or_else(|| ConnectFailure::AdbNotFound {
        adb_path: request.adb_path.clone(),
    })?;

    // A serial address is checked against `adb devices`, which tells
    // unauthorized and offline devices apart before MaaCore sees them.
    if request.address.contains(':') {
        return Ok(());
    }

    let devices = adb_devices(&adb).map_err(|detail| ConnectFailure::DeviceNotReady {
        address: request.address.clone(),
        detail,
    })?;

    for line in devices.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(serial) = fields.next() else {
            continue;
        };
        if serial != request.address {
            continue;
        }
        return match fields.next().unwrap_or("unknown") {
            "device" => Ok(()),
            "unauthorized" => Err(ConnectFailure::DeviceUnauthorized {
                address: request.address.clone(),
            }),
            "offline" => Err(ConnectFailure::DeviceOffline {
                address: request.address.clone(),
            }),
            other => Err(ConnectFailure::DeviceNotReady {
                address: request.address.clone(),
                detail: format!("adb reports state `{other}`"),
            }),
        };
    }

    Err(ConnectFailure::DeviceNotFound {
        address: request.address.clone(),
    })
}

fn adb_devices(adb: &std::path::Path) -> Result<String, String> {
    let mut child = Command::new(adb)
        .arg("devices")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("failed to run `{} devices`: {error}", adb.display()))?;

    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`{} devices` timed out after {PROBE_TIMEOUT:?}",
                    adb.display()
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "failed to wait for `{} devices`: {error}",
                    adb.display()
                ));
            }
        }
    }

    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut output).map_err(|error| {
            format!("failed to read `{} devices` output: {error}", adb.display())
        })?;
    }
    let _ = child.wait();
    Ok(output)
}

fn find_adb(configured: &str) -> Option<PathBuf> {
    let path = std::path::Path::new(configured);

    if configured.contains(std::path::MAIN_SEPARATOR) {
        return is_executable(path).then(|| path.to_path_buf());
    }

    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|directory| directory.join(configured))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.metadata()
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
}

fn classify_failure(request: &ConnectRequest, why: &str) -> ConnectFailure {
    match why {
        "ConfigNotFound" => ConnectFailure::ConfigNotFound {
            name: request.config_name.clone(),
        },
        why if why.contains("serial number but device not found")
            || why.contains("no devices found") =>
        {
            ConnectFailure::DeviceNotFound {
                address: request.address.clone(),
            }
        }
        why if why.contains("did not report") || why.contains("Connection command failed") => {
            ConnectFailure::AddressUnreachable {
                address: request.address.clone(),
                detail: why.to_owned(),
            }
        }
        why if why.contains("Uuid command failed")
            || why.contains("Uuid invalid")
            || why.contains("Android version") =>
        {
            ConnectFailure::DeviceNotReady {
                address: request.address.clone(),
                detail: why.to_owned(),
            }
        }
        other => ConnectFailure::CoreFailed {
            detail: other.to_owned(),
        },
    }
}

impl fmt::Display for SessionEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ready { version } => write!(f, "ready ({version})"),
            Self::InitFailed { reason } => write!(f, "init failed: {reason}"),
            Self::State(state) => write!(f, "{state:?}"),
            Self::Core(event) => write!(f, "core: {event:?}"),
            Self::Run(outcome) => write!(f, "run: {outcome:?}"),
            Self::Closed => f.write_str("closed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{FightParams, StartUpParams};
    use std::sync::Mutex;

    const FAKE_VERSION: &str = "fake 1.0";
    const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    #[derive(Clone, Default)]
    struct Calls(Arc<Mutex<Vec<String>>>);

    impl Calls {
        fn push(&self, call: impl Into<String>) {
            self.0.lock().expect("calls lock").push(call.into());
        }

        fn snapshot(&self) -> Vec<String> {
            self.0.lock().expect("calls lock").clone()
        }
    }

    #[derive(Clone)]
    struct FakeCore {
        probe: Result<(), ConnectFailure>,
        touch_mode: Result<(), String>,
        connect: Result<i32, String>,
        connected_after_polls: usize,
        disconnect_after_checks: Option<usize>,
        polls: usize,
        connected_checks: usize,
        failure: Option<ConnectFailure>,
        image: Option<Vec<u8>>,
        events: Vec<CoreEvent>,
        append_error: Option<String>,
        start: Result<(), String>,
        stop: Result<(), String>,
        next_task_id: i32,
        start_events: Vec<CoreEvent>,
        stop_events: Vec<CoreEvent>,
        started_events_sent: bool,
        stopped_events_sent: bool,
        calls: Calls,
    }

    impl Default for FakeCore {
        fn default() -> Self {
            Self {
                probe: Ok(()),
                touch_mode: Ok(()),
                connect: Ok(1),
                connected_after_polls: usize::MAX,
                disconnect_after_checks: None,
                polls: 0,
                connected_checks: 0,
                failure: None,
                image: None,
                events: Vec::new(),
                append_error: None,
                start: Ok(()),
                stop: Ok(()),
                next_task_id: 0,
                start_events: Vec::new(),
                stop_events: Vec::new(),
                started_events_sent: true,
                stopped_events_sent: true,
                calls: Calls::default(),
            }
        }
    }

    impl FakeCore {
        fn ready() -> Self {
            Self {
                connected_after_polls: 1,
                ..Self::default()
            }
        }
    }

    impl CoreFactory for FakeCore {
        fn open(self: Box<Self>) -> Result<Box<dyn CoreApi>, String> {
            Ok(self)
        }
    }

    impl CoreApi for FakeCore {
        fn version(&self) -> String {
            FAKE_VERSION.to_owned()
        }

        fn probe(&mut self, _request: &ConnectRequest) -> Result<(), ConnectFailure> {
            self.calls.push("probe");
            self.probe.clone()
        }

        fn set_touch_mode(&mut self, mode: TouchMode) -> Result<(), String> {
            self.calls.push(format!("touch:{mode}"));
            self.touch_mode.clone()
        }

        fn async_connect(&mut self, request: &ConnectRequest) -> Result<i32, String> {
            self.calls.push(format!("connect:{}", request.address));
            self.connect.clone()
        }

        fn connected(&mut self) -> bool {
            self.polls += 1;
            if self.polls < self.connected_after_polls {
                return false;
            }
            self.connected_checks += 1;
            match self.disconnect_after_checks {
                Some(limit) => self.connected_checks <= limit,
                None => true,
            }
        }

        fn append_task(&mut self, task: &TaskSpec) -> Result<i32, String> {
            self.calls
                .push(format!("append:{}:{}", task.task_type(), task.params()));
            if let Some(reason) = &self.append_error {
                return Err(reason.clone());
            }
            self.next_task_id += 1;
            Ok(self.next_task_id)
        }

        fn start(&mut self) -> Result<(), String> {
            self.calls.push("start");
            let result = self.start.clone();
            if result.is_ok() {
                self.started_events_sent = false;
            }
            result
        }

        fn stop(&mut self) -> Result<(), String> {
            self.calls.push("stop");
            let result = self.stop.clone();
            if result.is_ok() {
                self.stopped_events_sent = false;
            }
            result
        }

        fn take_connection_failure(&mut self) -> Option<ConnectFailure> {
            self.failure.take()
        }

        fn take_events(&mut self) -> Vec<CoreEvent> {
            if !self.started_events_sent && !self.start_events.is_empty() {
                self.started_events_sent = true;
                return std::mem::take(&mut self.start_events);
            }
            if !self.stopped_events_sent && !self.stop_events.is_empty() {
                self.stopped_events_sent = true;
                return std::mem::take(&mut self.stop_events);
            }
            std::mem::take(&mut self.events)
        }

        fn take_image(&mut self) -> Result<Option<Vec<u8>>, String> {
            self.calls.push("image");
            Ok(self.image.clone())
        }

        fn device_info(&mut self) -> DeviceInfo {
            DeviceInfo {
                uuid: Some("fake-uuid".to_owned()),
                resolution: Some((1920, 1080)),
            }
        }
    }

    fn request() -> ConnectRequest {
        ConnectRequest::new("adb", "emulator-5554", "General", TouchMode::Maatouch)
    }

    fn spawn(core: FakeCore) -> Session {
        Session::spawn(Box::new(core))
    }

    fn wait_ready(session: &Session) -> String {
        loop {
            match session.events().recv_timeout(Duration::from_secs(5)) {
                Ok(SessionEvent::Ready { version }) => return version,
                Ok(_) => continue,
                Err(error) => panic!("actor did not become ready: {error}"),
            }
        }
    }

    fn wait_state(session: &Session, wanted: impl Fn(&ConnectState) -> bool) -> ConnectState {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match session.events().recv_timeout(remaining) {
                Ok(SessionEvent::State(state)) if wanted(&state) => return state,
                Ok(_) => continue,
                Err(error) => {
                    panic!(
                        "state not reached: {error}; current = {:?}",
                        session.state()
                    )
                }
            }
        }
    }

    #[test]
    fn starts_idle_after_ready() {
        let session = spawn(FakeCore::default());

        match session.events().recv_timeout(Duration::from_secs(5)) {
            Ok(SessionEvent::Ready { version }) => assert_eq!(version, FAKE_VERSION),
            other => panic!("expected Ready, got {other:?}"),
        }
        match session.events().recv_timeout(Duration::from_secs(5)) {
            Ok(SessionEvent::State(ConnectState::Idle)) => {}
            other => panic!("expected Idle, got {other:?}"),
        }
        assert_eq!(session.state(), ConnectState::Idle);
    }

    #[test]
    fn core_events_are_forwarded_in_callback_order() {
        let core = FakeCore {
            events: vec![
                CoreEvent::from_message(10001, r#"{"what":"StartUp"}"#),
                CoreEvent::from_message(20001, r#"{"what":"Stage","details":{"stage":"1-7"}}"#),
                CoreEvent::from_message(3, r#"{"what":"AllTasksCompleted"}"#),
            ],
            ..FakeCore::default()
        };
        let session = spawn(core);
        wait_ready(&session);

        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.len() < 3 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match session.events().recv_timeout(remaining) {
                Ok(SessionEvent::Core(event)) => seen.push((event.kind, event.what, event.details)),
                Ok(_) => continue,
                Err(error) => panic!("core events did not arrive: {error}"),
            }
        }

        assert_eq!(seen[0].0, EventKind::TaskChain);
        assert_eq!(seen[0].1, "StartUp");
        assert_eq!(seen[1].0, EventKind::SubTask);
        assert_eq!(seen[1].1, "Stage");
        assert_eq!(seen[1].2["stage"], "1-7");
        assert_eq!(seen[2].0, EventKind::AllTasksCompleted);
    }

    #[test]
    fn connect_polls_until_connected() {
        let core = FakeCore::ready();
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);

        let ack = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(ack.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));

        match wait_state(&session, |state| {
            matches!(state, ConnectState::Connecting { .. })
        }) {
            ConnectState::Connecting { call_id, .. } => assert_eq!(call_id, 1),
            other => panic!("expected Connecting, got {other:?}"),
        }

        let state = wait_state(&session, |state| {
            matches!(state, ConnectState::Connected { .. })
        });
        match state {
            ConnectState::Connected { device } => {
                assert_eq!(device.uuid.as_deref(), Some("fake-uuid"));
                assert_eq!(device.resolution, Some((1920, 1080)));
            }
            other => panic!("expected Connected, got {other:?}"),
        }

        assert_eq!(
            calls.snapshot(),
            ["probe", "touch:maatouch", "connect:emulator-5554"]
        );
    }

    #[test]
    fn connect_times_out_at_the_deadline() {
        let session = spawn(FakeCore::default());
        wait_ready(&session);

        let timeout = Duration::from_millis(80);
        let started = Instant::now();
        let ack = session.connect(request(), timeout).expect("session open");
        assert_eq!(ack.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));

        let state = wait_state(&session, |state| {
            matches!(state, ConnectState::Failed { .. })
        });
        let elapsed = started.elapsed();

        assert_eq!(
            state,
            ConnectState::Failed {
                reason: ConnectFailure::Timeout { after: timeout }
            }
        );
        assert!(
            elapsed >= timeout,
            "failed before the deadline: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "timeout took too long: {elapsed:?}"
        );
    }

    #[test]
    fn core_callback_failure_wins_over_the_timeout() {
        let core = FakeCore {
            failure: Some(ConnectFailure::DeviceUnauthorized {
                address: "emulator-5554".to_owned(),
            }),
            ..FakeCore::default()
        };
        let session = spawn(core);
        wait_ready(&session);

        let started = Instant::now();
        session
            .connect(request(), Duration::from_secs(30))
            .expect("session open");

        let state = wait_state(&session, |state| {
            matches!(state, ConnectState::Failed { .. })
        });
        assert_eq!(
            state,
            ConnectState::Failed {
                reason: ConnectFailure::DeviceUnauthorized {
                    address: "emulator-5554".to_owned()
                }
            }
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn probe_failure_skips_the_core_connect() {
        let core = FakeCore {
            probe: Err(ConnectFailure::AdbNotFound {
                adb_path: "adb".to_owned(),
            }),
            ..FakeCore::default()
        };
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);

        let ack = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(
            ack.recv_timeout(Duration::from_secs(1)),
            Ok(Err(ConnectFailure::AdbNotFound {
                adb_path: "adb".to_owned()
            }))
        );
        assert_eq!(
            session.state(),
            ConnectState::Failed {
                reason: ConnectFailure::AdbNotFound {
                    adb_path: "adb".to_owned()
                }
            }
        );
        assert_eq!(calls.snapshot(), ["probe"]);
    }

    #[test]
    fn touch_mode_failure_is_reported() {
        let core = FakeCore {
            touch_mode: Err("minitouch is not available".to_owned()),
            ..FakeCore::default()
        };
        let session = spawn(core);
        wait_ready(&session);

        let ack = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(
            ack.recv_timeout(Duration::from_secs(1)),
            Ok(Err(ConnectFailure::TouchModeUnavailable {
                mode: TouchMode::Maatouch,
                reason: "minitouch is not available".to_owned()
            }))
        );
        assert_eq!(
            session.state(),
            ConnectState::Failed {
                reason: ConnectFailure::TouchModeUnavailable {
                    mode: TouchMode::Maatouch,
                    reason: "minitouch is not available".to_owned()
                }
            }
        );
    }

    #[test]
    fn rejected_async_connect_is_reported() {
        let core = FakeCore {
            connect: Err("AsstAsyncConnect returned call id 0".to_owned()),
            ..FakeCore::default()
        };
        let session = spawn(core);
        wait_ready(&session);

        let ack = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(
            ack.recv_timeout(Duration::from_secs(1)),
            Ok(Err(ConnectFailure::CoreRejected {
                reason: "AsstAsyncConnect returned call id 0".to_owned()
            }))
        );
        assert!(matches!(
            session.state(),
            ConnectState::Failed {
                reason: ConnectFailure::CoreRejected { .. }
            }
        ));
    }

    #[test]
    fn a_second_connect_while_connecting_is_rejected() {
        let session = spawn(FakeCore::default());
        wait_ready(&session);

        let first = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(first.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));
        wait_state(&session, |state| {
            matches!(state, ConnectState::Connecting { .. })
        });

        let second = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(
            second.recv_timeout(Duration::from_secs(1)),
            Ok(Err(ConnectFailure::AlreadyConnecting))
        );
        assert!(matches!(
            session.state(),
            ConnectState::Connecting { call_id: 1, .. }
        ));
    }

    #[test]
    fn capture_requires_a_connection() {
        let core = FakeCore {
            image: Some(PNG_MAGIC.to_vec()),
            ..FakeCore::default()
        };
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);

        let reply = session.capture().expect("session open");
        assert_eq!(
            reply.recv_timeout(Duration::from_secs(1)),
            Ok(Err(CaptureError::NotConnected))
        );
        assert!(!calls.snapshot().contains(&"screencap".to_owned()));
    }

    #[test]
    fn capture_returns_the_png_after_connecting() {
        let core = FakeCore {
            image: Some(PNG_MAGIC.to_vec()),
            ..FakeCore::ready()
        };
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);

        session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        wait_state(&session, |state| {
            matches!(state, ConnectState::Connected { .. })
        });

        let reply = session.capture().expect("session open");
        assert_eq!(
            reply.recv_timeout(Duration::from_secs(2)),
            Ok(Ok(PNG_MAGIC.to_vec()))
        );

        let calls = calls.snapshot();
        assert!(calls.contains(&"image".to_owned()), "{calls:?}");
    }

    #[test]
    fn a_missing_adb_is_classified_before_calling_the_core() {
        let mut request = request();
        request.adb_path = "/definitely/not/here/adb".to_owned();

        assert_eq!(
            probe_device(&request),
            Err(ConnectFailure::AdbNotFound {
                adb_path: "/definitely/not/here/adb".to_owned()
            })
        );
        assert!(find_adb("/definitely/not/here/adb").is_none());
    }

    #[cfg(unix)]
    fn fake_adb(directory: &std::path::Path, state: Option<&str>) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join("adb");
        let script = match state {
            Some(state) => format!(
                "#!/bin/sh\nprintf 'List of devices attached\\nemulator-5554\\t{state}\\n'\n"
            ),
            None => "#!/bin/sh\nprintf 'List of devices attached\\n'\n".to_owned(),
        };
        fs::write(&path, script).expect("write fake adb");
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).expect("chmod fake adb");
        path
    }

    #[cfg(unix)]
    #[test]
    fn probe_classifies_adb_device_states() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut request = request();
        request.address = "emulator-5554".to_owned();

        request.adb_path = fake_adb(directory.path(), Some("device"))
            .display()
            .to_string();
        assert_eq!(probe_device(&request), Ok(()));

        request.adb_path = fake_adb(directory.path(), Some("unauthorized"))
            .display()
            .to_string();
        assert_eq!(
            probe_device(&request),
            Err(ConnectFailure::DeviceUnauthorized {
                address: "emulator-5554".to_owned()
            })
        );

        request.adb_path = fake_adb(directory.path(), Some("offline"))
            .display()
            .to_string();
        assert_eq!(
            probe_device(&request),
            Err(ConnectFailure::DeviceOffline {
                address: "emulator-5554".to_owned()
            })
        );

        request.adb_path = fake_adb(directory.path(), None).display().to_string();
        assert_eq!(
            probe_device(&request),
            Err(ConnectFailure::DeviceNotFound {
                address: "emulator-5554".to_owned()
            })
        );
    }

    fn startup() -> TaskSpec {
        TaskSpec::StartUp(StartUpParams::default())
    }

    fn fight() -> TaskSpec {
        TaskSpec::Fight(FightParams::new("1-7", 6))
    }

    fn connect_ready(session: &Session) {
        let ack = session
            .connect(request(), Duration::from_secs(5))
            .expect("session open");
        assert_eq!(ack.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));
        wait_state(session, |state| {
            matches!(state, ConnectState::Connected { .. })
        });
    }

    fn wait_run(session: &Session) -> RunOutcome {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match session.events().recv_timeout(remaining) {
                Ok(SessionEvent::Run(outcome)) => return outcome,
                Ok(_) => continue,
                Err(error) => panic!("run outcome not reached: {error}"),
            }
        }
    }

    #[test]
    fn run_appends_tasks_then_starts() {
        let core = FakeCore::ready();
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        let reply = session.run(vec![startup(), fight()]).expect("session open");
        let started = reply
            .recv_timeout(Duration::from_secs(1))
            .expect("run acknowledgement")
            .expect("accepted");
        assert_eq!(started.task_ids, vec![1, 2]);

        assert_eq!(
            calls.snapshot(),
            [
                "probe",
                "touch:maatouch",
                "connect:emulator-5554",
                "append:StartUp:{\"client_type\":\"Official\",\"start_game_enabled\":true}",
                "append:Fight:{\"stage\":\"1-7\",\"times\":6}",
                "start",
            ]
        );
    }

    #[test]
    fn run_before_connect_is_rejected_without_touching_the_core() {
        let core = FakeCore::default();
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);

        let reply = session.run(vec![startup()]).expect("session open");
        assert_eq!(
            reply.recv_timeout(Duration::from_secs(1)),
            Ok(Err(TaskError::NotConnected))
        );
        assert!(calls.snapshot().is_empty());
    }

    #[test]
    fn invalid_tasks_never_reach_the_core() {
        let core = FakeCore::ready();
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        let invalid = TaskSpec::Fight(FightParams {
            stage: "1-7".to_owned(),
            times: Some(0),
            ..FightParams::default()
        });
        let reply = session.run(vec![invalid]).expect("session open");
        let acknowledgement = reply
            .recv_timeout(Duration::from_secs(1))
            .expect("acknowledgement");
        assert!(
            matches!(acknowledgement, Err(TaskError::Invalid(_))),
            "{acknowledgement:?}"
        );
        assert_eq!(
            calls.snapshot(),
            ["probe", "touch:maatouch", "connect:emulator-5554"]
        );
    }

    #[test]
    fn run_reports_all_tasks_completed() {
        let core = FakeCore {
            start_events: vec![
                CoreEvent::from_message(10001, r#"{"taskchain":"StartUp","taskid":1}"#),
                CoreEvent::from_message(3, r#"{"taskid":1,"finished_tasks":[1]}"#),
            ],
            ..FakeCore::ready()
        };
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        let reply = session.run(vec![startup()]).expect("session open");
        let started = reply.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(started.task_ids, vec![1]);

        assert_eq!(
            wait_run(&session),
            RunOutcome::Completed { task_ids: vec![1] }
        );
    }

    #[test]
    fn run_does_not_claim_a_startup_timeout_that_did_not_happen() {
        let core = FakeCore {
            start_events: vec![
                CoreEvent::from_message(10001, r#"{"taskchain":"StartUp","taskid":1}"#),
                CoreEvent::from_message(
                    20000,
                    r#"{"taskchain":"StartUp","taskid":1,"subtask":"ProcessTask","details":{"task":"StartUpBegin"}}"#,
                ),
                CoreEvent::from_message(10000, r#"{"taskchain":"StartUp","taskid":1}"#),
                CoreEvent::from_message(3, r#"{"taskid":1,"finished_tasks":[1]}"#),
            ],
            ..FakeCore::ready()
        };
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        session.run(vec![startup()]).expect("session open");

        let outcome = wait_run(&session);
        let RunOutcome::Failed { reasons, .. } = outcome else {
            panic!("expected Failed, got {outcome:?}");
        };
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(!reasons[0].contains("等待主界面超时"), "{reasons:?}");
        assert!(reasons[0].contains("StartUpBegin"), "{reasons:?}");
    }

    #[test]
    fn failure_reason_prefers_the_core_why_over_the_timeout_phrase() {
        let event = CoreEvent::from_message(
            10000,
            r#"{"taskchain":"StartUp","taskid":1,"why":"游戏未安装"}"#,
        );
        let reason = failure_reason(
            &event,
            Some(&("StartUpBegin".to_owned(), String::new())),
            STARTUP_TIMEOUT,
        );
        assert_eq!(reason, "StartUp: 游戏未安装");
    }

    #[test]
    fn failure_reason_uses_the_timeout_phrase_only_after_the_threshold() {
        let event = CoreEvent::from_message(10000, r#"{"taskchain":"StartUp","taskid":1}"#);
        let last = ("StartUpBegin".to_owned(), String::new());

        let timed_out = failure_reason(&event, Some(&last), STARTUP_TIMEOUT);
        assert!(timed_out.contains("等待主界面超时"), "{timed_out}");
        assert!(timed_out.contains("StartUpBegin"), "{timed_out}");

        let quick = failure_reason(&event, Some(&last), Duration::from_secs(1));
        assert!(!quick.contains("等待主界面超时"), "{quick}");
        assert!(quick.contains("未能在时限内完成"), "{quick}");
    }

    #[test]
    fn stop_waits_for_the_core_terminal_event() {
        let core = FakeCore {
            start_events: vec![CoreEvent::from_message(
                10001,
                r#"{"taskchain":"Fight","taskid":1}"#,
            )],
            stop_events: vec![
                CoreEvent::from_message(10004, r#"{"taskchain":"Fight","taskid":1}"#),
                // A late completion must not overwrite the user stop.
                CoreEvent::from_message(3, r#"{"taskid":1,"finished_tasks":[]}"#),
            ],
            ..FakeCore::ready()
        };
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        session.run(vec![fight()]).expect("session open");
        let reply = session.stop().expect("session open");
        assert_eq!(reply.recv_timeout(Duration::from_secs(1)), Ok(Ok(())));

        assert_eq!(
            wait_run(&session),
            RunOutcome::Stopped { task_ids: vec![1] }
        );
        assert!(calls.snapshot().contains(&"stop".to_owned()));
    }

    #[test]
    fn a_device_lost_while_running_stops_the_chain_and_reports_it() {
        let core = FakeCore {
            disconnect_after_checks: Some(1),
            start_events: vec![CoreEvent::from_message(
                10001,
                r#"{"taskchain":"Fight","taskid":1}"#,
            )],
            ..FakeCore::ready()
        };
        let calls = core.calls.clone();
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        let reply = session.run(vec![fight()]).expect("session open");
        let started = reply.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
        assert_eq!(started.task_ids, vec![1]);

        assert_eq!(
            wait_run(&session),
            RunOutcome::Disconnected { task_ids: vec![1] }
        );
        assert!(
            matches!(
                session.state(),
                ConnectState::Failed {
                    reason: ConnectFailure::DeviceLost { .. }
                }
            ),
            "{:?}",
            session.state()
        );
        assert!(calls.snapshot().contains(&"stop".to_owned()));
    }

    #[test]
    fn shutdown_joins_the_actor_and_rejects_later_commands() {
        let mut session = spawn(FakeCore::default());
        wait_ready(&session);
        session.shutdown();
        assert!(session.capture().is_err());
    }

    #[test]
    fn fake_core_teardown_destroys_the_assistant_before_the_callback_object() {
        struct Probe {
            name: &'static str,
            trace: Arc<Mutex<Vec<&'static str>>>,
        }

        impl Drop for Probe {
            fn drop(&mut self) {
                self.trace.lock().expect("trace lock").push(self.name);
            }
        }

        let trace = Arc::new(Mutex::new(Vec::new()));
        {
            let _resources = CoreResources {
                assistant: Some(Probe {
                    name: "AsstDestroy",
                    trace: Arc::clone(&trace),
                }),
                callback: Some(Probe {
                    name: "callback object released",
                    trace: Arc::clone(&trace),
                }),
                library: Some(Probe {
                    name: "library guard dropped",
                    trace: Arc::clone(&trace),
                }),
            };
        }

        assert_eq!(
            *trace.lock().expect("trace lock"),
            [
                "AsstDestroy",
                "callback object released",
                "library guard dropped"
            ]
        );
    }

    #[test]
    fn a_rejected_append_names_the_task_and_params() {
        let core = FakeCore {
            append_error: Some("AsstAppendTask returned 0".to_owned()),
            ..FakeCore::ready()
        };
        let session = spawn(core);
        wait_ready(&session);
        connect_ready(&session);

        let reply = session.run(vec![fight()]).expect("session open");
        let acknowledgement = reply.recv_timeout(Duration::from_secs(1)).unwrap();
        match acknowledgement {
            Err(TaskError::AppendRejected { task, params }) => {
                assert_eq!(task, "Fight");
                assert_eq!(params, r#"{"stage":"1-7","times":6}"#);
            }
            other => panic!("expected AppendRejected, got {other:?}"),
        }
    }

    #[test]
    fn core_failure_reasons_are_classified() {
        let request = request();

        assert_eq!(
            classify_failure(&request, "ConfigNotFound"),
            ConnectFailure::ConfigNotFound {
                name: "General".to_owned()
            }
        );
        assert!(matches!(
            classify_failure(
                &request,
                "Cannot connect: address appears to be serial number but device not found"
            ),
            ConnectFailure::DeviceNotFound { .. }
        ));
        assert!(matches!(
            classify_failure(&request, "Connection command did not report \"connected\""),
            ConnectFailure::AddressUnreachable { .. }
        ));
        assert!(matches!(
            classify_failure(&request, "Uuid command failed to exec"),
            ConnectFailure::DeviceNotReady { .. }
        ));
        assert_eq!(
            classify_failure(&request, "something new"),
            ConnectFailure::CoreFailed {
                detail: "something new".to_owned()
            }
        );
    }
}
