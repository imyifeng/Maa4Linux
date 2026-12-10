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
use crate::{Core, TouchMode};
use crossbeam_channel::{self as channel, Receiver, RecvTimeoutError, Sender, unbounded};

/// Default connection timeout when a caller does not set one.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How often `AsstConnected()` is polled while connecting.
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How often the actor drains callback messages when nothing else is due.
pub const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How long the actor waits for `AsstGetImage` to produce a frame.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Bound on the `adb devices` preflight so a wedged adb cannot hang the actor.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound on waiting for `AsstDestroy` during shutdown.
///
/// `AsstDestroy` joins MaaCore's worker threads; a connection attempt that is
/// stuck inside an adb call can keep it busy for tens of seconds. The actor
/// thread is detached once this budget is spent so the process can exit.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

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

    /// Stop the actor and wait up to [`SHUTDOWN_TIMEOUT`] for `AsstDestroy`.
    ///
    /// If the core does not stop in time (for example while an adb call is
    /// still blocking inside `AsstAsyncConnect`), the thread is detached so
    /// callers are not held hostage by core teardown.
    pub fn shutdown(&mut self) {
        let _ = self.commands.send(ActorCommand::Shutdown);
        let Some(join) = self.join.take() else {
            return;
        };

        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        while !join.is_finished() {
            if Instant::now() >= deadline {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = join.join();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown();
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
    Shutdown,
}

struct PendingCapture {
    reply: Sender<Result<Vec<u8>, CaptureError>>,
    deadline: Instant,
}

struct Actor {
    api: Box<dyn CoreApi>,
    commands: Receiver<ActorCommand>,
    events: Sender<SessionEvent>,
    state: Arc<RwLock<ConnectState>>,
    pending_capture: Option<PendingCapture>,
    connect_timeout: Duration,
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
        connect_timeout: DEFAULT_CONNECT_TIMEOUT,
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
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.tick(Instant::now());
        }

        if let Some(pending) = self.pending_capture.take() {
            let _ = pending.reply.send(Err(CaptureError::Core {
                reason: "session closed".to_owned(),
            }));
        }
        self.set_state(ConnectState::Idle);
        let _ = self.events.send(SessionEvent::Closed);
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

    fn tick(&mut self, now: Instant) {
        self.poll_events();

        if let ConnectState::Connecting { deadline, .. } = self.state() {
            if let Some(reason) = self.api.take_connection_failure() {
                self.fail(reason);
            } else if self.api.connected() {
                let device = self.api.device_info();
                self.set_state(ConnectState::Connected { device });
            } else if now >= deadline {
                self.fail(ConnectFailure::Timeout {
                    after: self.connect_timeout,
                });
            }
        }

        self.poll_capture(now);
    }

    /// Forward every callback message the core produced since the last tick.
    fn poll_events(&mut self) {
        for event in self.api.take_events() {
            // A slow caller blocks here on purpose: that is the signal for the
            // callback queue to start dropping sub-tasks, instead of hiding
            // the backlog in an unbounded channel.
            let _ = self.events.send(SessionEvent::Core(event));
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
        wait = wait.min(EVENT_POLL_INTERVAL);

        wait.max(Duration::from_millis(1))
    }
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
    // Field order matters: the assistant is destroyed explicitly in `Drop`,
    // then the callback sink, and only then the library is unloaded.
    assistant: Option<Assistant>,
    _sink: Box<CallbackSink>,
    events: EventReceiver,
    failure: Option<ConnectFailure>,
    request: Option<ConnectRequest>,
    device: DeviceInfo,
    _core: Core,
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

        Ok(Self {
            assistant: Some(assistant),
            _sink: sink,
            events,
            failure: None,
            request: None,
            device: DeviceInfo::default(),
            _core: core,
        })
    }

    fn assistant(&self) -> Result<&Assistant, String> {
        self.assistant
            .as_ref()
            .ok_or_else(|| "assistant handle is gone".to_owned())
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

impl Drop for RealCore {
    fn drop(&mut self) {
        // Destroy the handle first so no callback can run after the sink drops.
        self.assistant.take();
        self._sink.sender.close();
    }
}

impl CoreApi for RealCore {
    fn version(&self) -> String {
        self._core.version().to_owned()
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
        self.assistant
            .as_ref()
            .map(Assistant::connected)
            .unwrap_or(false)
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
            Self::Closed => f.write_str("closed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        polls: usize,
        failure: Option<ConnectFailure>,
        image: Option<Vec<u8>>,
        events: Vec<CoreEvent>,
        calls: Calls,
    }

    impl Default for FakeCore {
        fn default() -> Self {
            Self {
                probe: Ok(()),
                touch_mode: Ok(()),
                connect: Ok(1),
                connected_after_polls: usize::MAX,
                polls: 0,
                failure: None,
                image: None,
                events: Vec::new(),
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
            self.polls >= self.connected_after_polls
        }

        fn take_connection_failure(&mut self) -> Option<ConnectFailure> {
            self.failure.take()
        }

        fn take_events(&mut self) -> Vec<CoreEvent> {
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
