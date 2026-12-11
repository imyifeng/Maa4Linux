//! Main window shell: custom titlebar, startup gate, four tabs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, Entity, Hsla, IntoElement,
    ParentElement, Render, SharedString, Styled, Subscription, Window, WindowBounds, WindowOptions,
    div, prelude::*, px, size,
};
use maa::{
    CLIENT_TYPES, DroneUse, FightParams, InfrastMode, StartUpParams, TaskSpec, TaskType, TouchMode,
};
use maa4linux::autostart;
use maa4linux::config::{Config, DEFAULT_DEBOUNCE, TaskConfig, ThemeMode};
use maa4linux::connect::{self, ConnectionReport, RUNTIME_INSTALL_COMMAND};
use maa4linux::paths::{Env, RuntimeLayout};
use maa4linux::runtime::{self, RealCoreLoader};
use ui_kit::widgets::{Checkbox, Disableable, Input, InputEvent, InputState, Root, Switch};
use ui_kit::{Token, UI_FONT_FAMILY, UiTheme};

use crate::controller::{self, RuntimeGate};
use crate::window::Decorations;

const TITLEBAR_HEIGHT: f32 = 32.0;
const TABBAR_HEIGHT: f32 = 40.0;
const WINDOW_WIDTH: f32 = 800.0;
const WINDOW_HEIGHT: f32 = 600.0;
const PROBE_POLL: Duration = Duration::from_millis(50);

/// Values loaded before the window exists, so the first frame can already use
/// the configured theme and show a config error without opening a window.
pub struct Startup {
    pub env: Env,
    pub config_path: Option<PathBuf>,
    pub config: Result<Config, String>,
}

/// Open the one and only application window.
pub fn open(cx: &mut App, decorations: Decorations, startup: Startup) {
    let bounds = Bounds::centered(None, size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), cx);
    let title = ui_kit::t!("app.title");

    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: decorations.draws_custom_titlebar(),
                ..Default::default()
            }),
            app_id: Some("maa4linux".to_owned()),
            window_decorations: Some(decorations.gpui()),
            ..Default::default()
        },
        move |window, cx| {
            let shell = cx.new(|cx| Shell::new(window, cx, decorations, startup));
            shell.update(cx, |this, cx| this.start_runtime_check(cx));
            cx.new(|cx| Root::new(shell, window, cx))
        },
    )
    .detach_and_log_err(cx);

    cx.activate(true);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    OneKey,
    Copilot,
    Tools,
    Settings,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::OneKey, Tab::Copilot, Tab::Tools, Tab::Settings];

    fn label_key(self) -> &'static str {
        match self {
            Tab::OneKey => "tab.one_key",
            Tab::Copilot => "tab.copilot",
            Tab::Tools => "tab.tools",
            Tab::Settings => "tab.settings",
        }
    }

    fn element_id(self) -> &'static str {
        match self {
            Tab::OneKey => "tab-one-key",
            Tab::Copilot => "tab-copilot",
            Tab::Tools => "tab-tools",
            Tab::Settings => "tab-settings",
        }
    }
}

#[derive(Debug, Clone, Default)]
enum ProbeState {
    #[default]
    Idle,
    Running,
    Success {
        resolution: Option<(u32, u32)>,
        elapsed: Duration,
    },
    Failed(String),
}

struct ProbeJob {
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

struct Shell {
    decorations: Decorations,
    tab: Tab,

    env: Env,
    config_path: Option<PathBuf>,
    config: Option<Config>,
    config_error: Option<String>,
    layout: Option<RuntimeLayout>,
    layout_error: Option<String>,
    /// `None` while the runtime inspection runs.
    runtime: Option<RuntimeGate>,
    writer: Option<maa4linux::config::ConfigWriter>,
    save_error: Option<String>,

    adb_input: Entity<InputState>,
    address_input: Entity<InputState>,
    expanded: Option<TaskType>,
    stage_input: Entity<InputState>,
    times_input: Entity<InputState>,
    medicine_input: Entity<InputState>,
    stone_input: Entity<InputState>,
    history_open: bool,
    detected: Option<String>,

    probe: ProbeState,
    probe_job: Option<ProbeJob>,

    autostart_path: Option<PathBuf>,
    autostart_enabled: bool,
    autostart_error: Option<String>,

    copied_command: bool,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        decorations: Decorations,
        startup: Startup,
    ) -> Self {
        let Startup {
            env,
            config_path,
            config,
        } = startup;
        let (mut config, config_error) = match config {
            Ok(config) => (Some(config), None),
            Err(error) => (None, Some(error)),
        };
        if let Some(config) = config.as_mut() {
            config.ensure_default_queue();
        }

        let (layout, layout_error) = match (&config, env.config_path()) {
            (Some(config), Ok(_)) => match RuntimeLayout::resolve(config, &env) {
                Ok(layout) => (Some(layout), None),
                Err(error) => (None, Some(format!("cannot resolve paths: {error}"))),
            },
            (_, Err(error)) => (None, Some(format!("cannot resolve paths: {error}"))),
            (None, _) => (None, None),
        };

        let connection = config
            .as_ref()
            .map(|config| config.connection.clone())
            .unwrap_or_default();

        let adb_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ui_kit::t!("settings.connection.adb.placeholder"))
                .default_value(connection.adb_path.clone())
        });
        let address_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ui_kit::t!("settings.connection.address.placeholder"))
                .default_value(connection.address.clone())
        });

        let adb_subscription = cx.subscribe(&adb_input, |this, _, event: &InputEvent, cx| {
            if matches!(
                event,
                InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
            ) {
                this.sync_adb(cx);
            }
        });
        let address_subscription =
            cx.subscribe(&address_input, |this, _, event: &InputEvent, cx| {
                if matches!(
                    event,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    this.sync_address(cx);
                }
            });

        let fight = config
            .as_ref()
            .and_then(|config| {
                config
                    .tasks
                    .iter()
                    .find(|task| task.task_type == TaskType::Fight.as_str())
            })
            .map(|task| TaskSpec::from_params(TaskType::Fight, &task.params))
            .unwrap_or(TaskSpec::default_for(TaskType::Fight));
        let fight = match fight {
            TaskSpec::Fight(params) => params,
            _ => FightParams::default_for_queue(),
        };

        let stage_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(ui_kit::t!("queue.params.stage.placeholder"))
                .default_value(fight.stage.clone())
        });
        let times_input = cx.new(|cx| {
            InputState::new(window, cx).default_value(
                fight
                    .times
                    .map(|times| times.to_string())
                    .unwrap_or_default(),
            )
        });
        let medicine_input = cx
            .new(|cx| InputState::new(window, cx).default_value(fight.medicine.max(1).to_string()));
        let stone_input =
            cx.new(|cx| InputState::new(window, cx).default_value(fight.stone.max(1).to_string()));

        let fight_subscriptions = [&stage_input, &times_input, &medicine_input, &stone_input]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(
                        event,
                        InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                    ) {
                        this.sync_fight_inputs(cx);
                    }
                })
            })
            .collect::<Vec<_>>();

        let writer = config_path
            .clone()
            .map(|path| maa4linux::config::ConfigWriter::spawn(path, DEFAULT_DEBOUNCE));

        let autostart_path = autostart::path_for(&env).ok();
        let autostart_enabled = autostart_path.as_deref().is_some_and(autostart::is_enabled);

        // Opening the GUI is the upgrade point: a v1 file is migrated in
        // memory on load, and this immediate write persists it as v2. Unknown
        // fields round-trip unchanged.
        if let (Some(writer), Some(config)) = (&writer, &config) {
            writer.save_now(config.clone());
        }

        Self {
            decorations,
            tab: Tab::OneKey,
            env,
            config_path,
            config,
            config_error,
            layout,
            layout_error,
            runtime: None,
            writer,
            save_error: None,
            adb_input,
            address_input,
            expanded: None,
            stage_input,
            times_input,
            medicine_input,
            stone_input,
            history_open: false,
            detected: None,
            probe: ProbeState::Idle,
            probe_job: None,
            autostart_path,
            autostart_enabled,
            autostart_error: None,
            copied_command: false,
            _subscriptions: {
                let mut subscriptions = vec![adb_subscription, address_subscription];
                subscriptions.extend(fight_subscriptions);
                subscriptions
            },
        }
    }

    fn start_runtime_check(&mut self, cx: &mut Context<Self>) {
        self.runtime = None;
        self.layout_error = None;

        let Some(layout) = self.layout.clone() else {
            let reason = self
                .config_error
                .clone()
                .or_else(|| self.layout_error.clone())
                .unwrap_or_else(|| ui_kit::t!("runtime.blocked.desc"));
            self.layout_error = Some(reason.clone());
            self.runtime = Some(RuntimeGate::Blocked {
                path: String::new(),
                reason,
                next_step: String::new(),
            });
            return;
        };

        let root = layout.runtime_root.clone();
        cx.spawn(async move |this, cx| {
            let inspected = cx
                .background_executor()
                .spawn(async move { runtime::inspect(&layout, &RealCoreLoader) })
                .await;
            let gate = controller::runtime_gate(&root, inspected);
            let _ = this.update(cx, |this, cx| {
                this.runtime = Some(gate);
                cx.notify();
            });
        })
        .detach();
    }

    fn retry_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_config(window, cx);
        self.start_runtime_check(cx);
        cx.notify();
    }

    fn reload_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.config_path.clone() else {
            self.config_error = Some("cannot resolve the config path".to_owned());
            return;
        };

        match Config::load(&path) {
            Ok(mut config) => {
                config.ensure_default_queue();
                self.set_input(
                    &self.adb_input,
                    config.connection.adb_path.clone(),
                    window,
                    cx,
                );
                self.set_input(
                    &self.address_input,
                    config.connection.address.clone(),
                    window,
                    cx,
                );
                match RuntimeLayout::resolve(&config, &self.env) {
                    Ok(layout) => {
                        self.layout = Some(layout);
                        self.layout_error = None;
                    }
                    Err(error) => {
                        self.layout = None;
                        self.layout_error = Some(format!("cannot resolve paths: {error}"));
                    }
                }
                self.config = Some(config);
                self.config_error = None;
                self.push_fight_inputs(window, cx);
                if self.writer.is_none() {
                    self.writer = Some(maa4linux::config::ConfigWriter::spawn(
                        path,
                        DEFAULT_DEBOUNCE,
                    ));
                }
            }
            Err(error) => {
                self.config = None;
                self.layout = None;
                self.config_error = Some(error.to_string());
            }
        }
    }

    fn set_input(
        &self,
        input: &Entity<InputState>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        input.update(cx, |state, cx| state.set_value(value, window, cx));
    }

    fn sync_adb(&mut self, cx: &mut Context<Self>) {
        let value = self.adb_input.read(cx).value().to_string();
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.connection.adb_path == value {
            return;
        }
        config.connection.adb_path = value;
        self.schedule_save();
    }

    fn sync_address(&mut self, cx: &mut Context<Self>) {
        let value = self.address_input.read(cx).value().to_string();
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.connection.address == value {
            return;
        }
        config.connection.address = value;
        self.schedule_save();
    }

    fn toggle_expanded(&mut self, kind: TaskType, cx: &mut Context<Self>) {
        self.expanded = if self.expanded == Some(kind) {
            None
        } else {
            Some(kind)
        };
        cx.notify();
    }

    fn task_mut(&mut self, kind: TaskType) -> Option<&mut TaskConfig> {
        self.config
            .as_mut()?
            .tasks
            .iter_mut()
            .find(|task| task.task_type == kind.as_str())
    }

    /// Rewrite one card's params while keeping keys this client does not
    /// manage, then persist. Returns false when the card is missing.
    fn edit_task(&mut self, kind: TaskType, edit: impl FnOnce(&mut TaskSpec)) -> bool {
        let Some(task) = self.task_mut(kind) else {
            return false;
        };
        let old = task.params.clone();
        let mut spec = TaskSpec::from_params(kind, &old);
        edit(&mut spec);
        task.params = spec.merge_params(&old);
        self.schedule_save();
        true
    }

    fn set_enabled(&mut self, kind: TaskType, enabled: bool, cx: &mut Context<Self>) {
        let Some(task) = self.task_mut(kind) else {
            return;
        };
        if task.enabled == enabled {
            return;
        }
        task.enabled = enabled;
        self.schedule_save();
        cx.notify();
    }

    fn set_client_type(&mut self, client_type: &'static str, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::StartUp, move |spec| {
            if let TaskSpec::StartUp(params) = spec {
                params.client_type = client_type.to_owned();
            }
        }) {
            cx.notify();
        }
    }

    fn set_start_game(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::StartUp, move |spec| {
            if let TaskSpec::StartUp(params) = spec {
                params.start_game_enabled = enabled;
            }
        }) {
            cx.notify();
        }
    }

    fn set_times_enabled(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Fight, move |spec| {
            if let TaskSpec::Fight(params) = spec {
                params.times = if enabled {
                    Some(params.times.unwrap_or(1).max(1))
                } else {
                    None
                };
            }
        }) {
            self.push_fight_inputs(window, cx);
            cx.notify();
        }
    }

    fn set_medicine_enabled(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Fight, move |spec| {
            if let TaskSpec::Fight(params) = spec {
                params.medicine = if enabled { params.medicine.max(1) } else { 0 };
            }
        }) {
            self.push_fight_inputs(window, cx);
            cx.notify();
        }
    }

    fn set_stone_enabled(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Fight, move |spec| {
            if let TaskSpec::Fight(params) = spec {
                params.stone = if enabled { params.stone.max(1) } else { 0 };
            }
        }) {
            self.push_fight_inputs(window, cx);
            cx.notify();
        }
    }

    fn set_series(&mut self, series: i32, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Fight, move |spec| {
            if let TaskSpec::Fight(params) = spec {
                params.series = Some(series);
            }
        }) {
            cx.notify();
        }
    }

    fn fight_params(&self) -> FightParams {
        let Some(task) = self.config.as_ref().and_then(|config| {
            config
                .tasks
                .iter()
                .find(|task| task.task_type == TaskType::Fight.as_str())
        }) else {
            return FightParams::default_for_queue();
        };
        match TaskSpec::from_params(TaskType::Fight, &task.params) {
            TaskSpec::Fight(params) => params,
            _ => FightParams::default_for_queue(),
        }
    }

    fn push_fight_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        let params = self.fight_params();
        self.set_input(&self.stage_input, params.stage, window, cx);
        self.set_input(
            &self.times_input,
            params
                .times
                .map(|times| times.to_string())
                .unwrap_or_default(),
            window,
            cx,
        );
        self.set_input(
            &self.medicine_input,
            params.medicine.max(1).to_string(),
            window,
            cx,
        );
        self.set_input(
            &self.stone_input,
            params.stone.max(1).to_string(),
            window,
            cx,
        );
    }

    fn sync_fight_inputs(&mut self, cx: &mut Context<Self>) {
        let stage = self.stage_input.read(cx).value().to_string();
        let times = self.times_input.read(cx).value().to_string();
        let medicine = self.medicine_input.read(cx).value().to_string();
        let stone = self.stone_input.read(cx).value().to_string();

        let Some(task) = self.task_mut(TaskType::Fight) else {
            return;
        };
        let old = task.params.clone();
        let mut spec = TaskSpec::from_params(TaskType::Fight, &old);
        let TaskSpec::Fight(params) = &mut spec else {
            return;
        };
        params.stage = stage;
        if params.times.is_some() {
            params.times = Some(clamp_number(&times, 1, 999));
        }
        if params.medicine > 0 {
            params.medicine = clamp_number(&medicine, 1, 99);
        }
        if params.stone > 0 {
            params.stone = clamp_number(&stone, 1, 99);
        }
        let merged = spec.merge_params(&old);
        if task.params != merged {
            task.params = merged;
            self.schedule_save();
        }
    }

    fn move_task(&mut self, from: TaskType, to: TaskType, cx: &mut Context<Self>) {
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if controller::move_task(&mut config.tasks, from.as_str(), to.as_str()) {
            self.schedule_save();
            cx.notify();
        }
    }

    fn schedule_save(&self) {
        if let (Some(writer), Some(config)) = (&self.writer, &self.config) {
            writer.schedule(config.clone());
        }
    }

    fn detect_adb(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match connect::detect_adb() {
            Some(path) => {
                let text = path.display().to_string();
                self.set_input(&self.adb_input, text.clone(), window, cx);
                self.detected = Some(ui_kit::t!("settings.connection.detected", text));
            }
            None => {
                self.detected = Some(ui_kit::t!("settings.connection.not_detected"));
            }
        }
        self.sync_adb(cx);
        cx.notify();
    }

    fn set_touch_mode(&mut self, mode: TouchMode, cx: &mut Context<Self>) {
        let Some(config) = self.config.as_mut() else {
            return;
        };
        if config.connection.touch_mode == mode {
            return;
        }
        config.connection.touch_mode = mode;
        self.schedule_save();
        cx.notify();
    }

    fn pick_address(&mut self, address: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input(&self.address_input, address, window, cx);
        self.sync_address(cx);
        self.history_open = false;
        cx.notify();
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        if let Some(config) = self.config.as_mut() {
            config.connection.address_history.clear();
            self.schedule_save();
        }
        self.history_open = false;
        cx.notify();
    }

    fn set_theme(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if let Some(config) = self.config.as_mut() {
            if config.ui.theme == mode {
                return;
            }
            config.ui.theme = mode;
        }
        let gpui_mode = match mode {
            ThemeMode::Light => ui_kit::Mode::Light,
            ThemeMode::Dark => ui_kit::Mode::Dark,
        };
        ui_kit::theme::set_mode(cx, gpui_mode);
        cx.refresh_windows();
        if let (Some(writer), Some(config)) = (&self.writer, &self.config) {
            writer.save_now(config.clone());
        }
        cx.notify();
    }

    fn set_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let Some(path) = self.autostart_path.clone() else {
            self.autostart_error = Some(ui_kit::t!("settings.startup.unavailable"));
            cx.notify();
            return;
        };

        let outcome = if enabled {
            std::env::current_exe()
                .map_err(|error| error.to_string())
                .and_then(|executable| {
                    autostart::enable(&path, &executable).map_err(|error| error.to_string())
                })
        } else {
            autostart::disable(&path).map_err(|error| error.to_string())
        };

        match outcome {
            Ok(()) => {
                self.autostart_enabled = enabled;
                self.autostart_error = None;
            }
            Err(error) => {
                self.autostart_error = Some(ui_kit::t!("settings.startup.error", error));
            }
        }
        cx.notify();
    }

    fn start_probe(&mut self, cx: &mut Context<Self>) {
        let Some(config) = self.config.clone() else {
            return;
        };
        let Some(layout) = self.layout.clone() else {
            self.probe = ProbeState::Failed(ui_kit::t!("runtime.blocked.desc"));
            cx.notify();
            return;
        };

        let address = self.address_input.read(cx).value().trim().to_owned();
        if address.is_empty() {
            self.probe = ProbeState::Failed(ui_kit::t!("settings.connection.test.empty_address"));
            cx.notify();
            return;
        }

        let mut form = config.connection.clone();
        form.adb_path = self.adb_input.read(cx).value().trim().to_owned();
        form.address = address;
        let request = form.connect_request();
        let timeout = config.connection.timeout;

        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let thread_config = config.clone();
        let thread_layout = layout.clone();
        let (sender, receiver) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("maa4linux-connect-test".to_owned())
            .spawn(move || {
                let result = connect::probe(
                    &thread_config,
                    &thread_layout,
                    &request,
                    timeout,
                    &thread_cancel,
                )
                .map_err(|error| error.to_string());
                let _ = sender.send(result);
            })
            .expect("failed to spawn the connection-test thread");

        self.probe_job = Some(ProbeJob {
            cancel,
            join: Some(join),
        });
        self.probe = ProbeState::Running;
        self.poll_probe(receiver, cx);
        cx.notify();
    }

    fn poll_probe(
        &mut self,
        receiver: Receiver<Result<ConnectionReport, String>>,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn(async move |this, cx| {
            loop {
                match receiver.try_recv() {
                    Ok(result) => {
                        let _ = this.update(cx, |this, cx| this.finish_probe(result, cx));
                        break;
                    }
                    Err(TryRecvError::Empty) => {
                        cx.background_executor().timer(PROBE_POLL).await;
                    }
                    Err(TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |this, cx| {
                            this.finish_probe(
                                Err("the connection test stopped unexpectedly".to_owned()),
                                cx,
                            )
                        });
                        break;
                    }
                }
            }
        });
        task.detach();
    }

    fn finish_probe(&mut self, result: Result<ConnectionReport, String>, cx: &mut Context<Self>) {
        if let Some(job) = self.probe_job.take()
            && let Some(join) = job.join
        {
            let _ = join.join();
        }
        match result {
            Ok(report) => {
                if let Some(config) = self.config.as_mut() {
                    config.remember_address(&report.address);
                }
                self.schedule_save();
                self.probe = ProbeState::Success {
                    resolution: report.resolution,
                    elapsed: report.elapsed,
                };
            }
            Err(message) => {
                self.probe = ProbeState::Failed(message);
            }
        }
        cx.notify();
    }

    fn stop_probe(&mut self) {
        if let Some(job) = self.probe_job.take() {
            job.cancel.store(true, Ordering::SeqCst);
            if let Some(join) = job.join {
                let _ = join.join();
            }
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_probe();
        if let Some(writer) = &self.writer
            && let Err(error) = writer.flush()
        {
            eprintln!("warn: {error}");
        }
        window.remove_window();
        cx.notify();
    }

    fn titlebar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = theme.color(Token::TitlebarBg);
        let text = theme.color(Token::TitlebarText);
        let close_hover = theme.color(Token::TitlebarCloseHover);
        let close_text = theme.color(Token::TitlebarCloseText);
        let border = theme.color(Token::Border);

        div()
            .id("titlebar")
            .flex_none()
            .h(px(TITLEBAR_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .bg(bg)
            .border_b_1()
            .border_color(border)
            .on_click(|event, window, _| {
                if event.click_count() == 2 {
                    window.zoom_window();
                }
            })
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .pl_3()
                    .text_sm()
                    .text_color(text)
                    .on_mouse_move(|event, window, _| {
                        if event.dragging() {
                            window.start_window_move();
                        }
                    })
                    .child(SharedString::from(ui_kit::t!("app.title"))),
            )
            .child(window_button(
                "titlebar-minimize",
                "−",
                theme.color(Token::TitlebarButtonHover),
                text,
                |_, window, _| window.minimize_window(),
            ))
            .child(window_button(
                "titlebar-maximize",
                "□",
                theme.color(Token::TitlebarButtonHover),
                text,
                |_, window, _| window.zoom_window(),
            ))
            .child(
                div()
                    .id("titlebar-close")
                    .flex_none()
                    .w(px(46.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(14.))
                    .text_color(if close_text != text { close_text } else { text })
                    .cursor_pointer()
                    .hover(move |style| style.bg(close_hover))
                    .child("✕")
                    .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
            )
    }

    fn tab_button(&self, tab: Tab, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tab == tab;
        let bg = if active {
            theme.color(Token::TabActiveBg)
        } else {
            theme.color(Token::TabInactiveBg)
        };
        let text = if active {
            theme.color(Token::TabActiveText)
        } else {
            theme.color(Token::TabInactiveText)
        };
        let accent = theme.color(Token::Accent);
        let hover_text = tab_hover_text(active, text, accent);

        div()
            .id(tab.element_id())
            .h_full()
            .px_4()
            .flex()
            .items_center()
            .justify_center()
            .bg(bg)
            .text_color(text)
            .text_sm()
            .cursor_pointer()
            .hover(move |style| style.text_color(hover_text))
            .child(SharedString::from(ui_kit::t!(tab.label_key())))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.tab != tab {
                    this.tab = tab;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn tab_bar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .h(px(TABBAR_HEIGHT))
            .w_full()
            .flex()
            .items_stretch()
            .bg(theme.color(Token::PanelBg))
            .border_b_1()
            .border_color(theme.color(Token::Border))
            .children(
                Tab::ALL
                    .into_iter()
                    .map(|tab| self.tab_button(tab, theme, cx)),
            )
            .into_any_element()
    }

    fn content(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let page: AnyElement = match self.tab {
            Tab::OneKey => self.one_key_page(theme, cx),
            Tab::Copilot => coming_page(theme, "copilot.title", "copilot.coming", "copilot.desc"),
            Tab::Tools => coming_page(theme, "tools.title", "tools.coming", "tools.desc"),
            Tab::Settings => self.settings_page(theme, cx),
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(theme.color(Token::WindowBg))
            .p_4()
            .child(page)
            .into_any_element()
    }

    fn one_key_page(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let tasks: Vec<TaskConfig> = self
            .config
            .as_ref()
            .map(|config| {
                config
                    .tasks
                    .iter()
                    .filter(|task| TaskType::parse(&task.task_type).is_some())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let cards = tasks
            .iter()
            .map(|task| self.queue_card(task, theme, cx))
            .collect::<Vec<_>>();

        let plan = controller::QueuePlan::from_tasks(&tasks);
        let pending = if plan.is_empty() {
            ui_kit::t!("queue.start.empty")
        } else {
            let pending = ui_kit::t!("queue.start.pending", plan.tasks.len());
            if plan.skipped.is_empty() {
                pending
            } else {
                ui_kit::t!("queue.start.skipped", pending, plan.skipped.len())
            }
        };

        let start = div()
            .id("queue-start")
            .px_4()
            .py_1()
            .rounded_md()
            .bg(theme.color(Token::Border))
            .text_color(theme.color(Token::TextTertiary))
            .text_sm()
            .child(SharedString::from(ui_kit::t!("queue.start")));

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(SharedString::from(ui_kit::t!("onekey.title"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.color(Token::TextTertiary))
                            .child(SharedString::from(ui_kit::t!("queue.drag_hint"))),
                    ),
            )
            .child(
                div()
                    .id("queue-cards")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .overflow_y_scroll()
                    .children(cards),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.color(Token::TextTertiary))
                            .child(SharedString::from(pending)),
                    )
                    .child(start),
            )
            .into_any_element()
    }

    fn queue_card(&self, task: &TaskConfig, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let Some(kind) = TaskType::parse(&task.task_type) else {
            return div().into_any_element();
        };
        let spec = TaskSpec::from_params(kind, &task.params);
        let enabled = task.enabled;
        let expanded = self.expanded == Some(kind);
        let hover_bg = theme.color(Token::TitlebarButtonHover);
        let gear = if expanded { "\u{25be}" } else { "\u{2699}" };

        let header = div()
            .id(SharedString::from(format!("queue-head-{}", kind.as_str())))
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .size(px(8.))
                    .flex_none()
                    .rounded_full()
                    .bg(if enabled {
                        theme.color(Token::Success)
                    } else {
                        theme.color(Token::Border)
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if enabled {
                        theme.color(Token::TextPrimary)
                    } else {
                        theme.color(Token::TextTertiary)
                    })
                    .child(SharedString::from(ui_kit::t!(card_name_key(kind)))),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_xs()
                    .text_color(theme.color(Token::TextSecondary))
                    .child(SharedString::from(self.queue_summary(kind, &spec))),
            )
            .child(queue_switch(
                format!("queue-switch-{}", kind.as_str()),
                enabled,
                theme,
                cx.listener(move |this, _, _, cx| this.set_enabled(kind, !enabled, cx)),
            ))
            .child(
                div()
                    .id(SharedString::from(format!("queue-gear-{}", kind.as_str())))
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .text_color(theme.color(Token::TextTertiary))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg))
                    .child(SharedString::from(gear))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_expanded(kind, cx))),
            );

        let ghost_label = SharedString::from(ui_kit::t!(card_name_key(kind)));
        let ghost_bg = theme.color(Token::CardBg);
        let ghost_text = theme.color(Token::TextPrimary);
        let header = header.on_drag(kind, move |_, _, _, cx| {
            cx.new(|_| DragGhost {
                label: ghost_label.clone(),
                bg: ghost_bg,
                text: ghost_text,
            })
        });

        let mut card = div()
            .id(SharedString::from(format!("queue-card-{}", kind.as_str())))
            .w_full()
            .flex_none()
            .bg(theme.color(Token::CardBg))
            .border_1()
            .border_color(theme.color(Token::Border))
            .rounded_lg()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(header)
            .on_drop(
                cx.listener(move |this, from: &TaskType, _, cx| this.move_task(*from, kind, cx)),
            );

        if expanded {
            card = card.child(self.queue_card_body(kind, &spec, theme, cx));
        }

        card.into_any_element()
    }

    fn queue_card_body(
        &self,
        kind: TaskType,
        spec: &TaskSpec,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match spec {
            TaskSpec::StartUp(params) => self.startup_body(params, theme, cx),
            TaskSpec::Fight(params) => self.fight_body(params, theme, cx),
            _ => self.read_only_body(kind, spec, theme),
        };
        div()
            .border_t_1()
            .border_color(theme.color(Token::Border))
            .pt_2()
            .child(body)
            .into_any_element()
    }

    fn startup_body(
        &self,
        params: &StartUpParams,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows: Vec<AnyElement> = vec![field_label(theme, "queue.params.client_type")];
        let mut clients = div().flex().flex_wrap().gap_1();
        for client in CLIENT_TYPES {
            clients = clients.child(choice_button(
                format!("queue-client-{client}"),
                client,
                params.client_type == client,
                theme,
                cx.listener(move |this, _, _, cx| this.set_client_type(client, cx)),
            ));
        }
        rows.push(clients.into_any_element());
        rows.push(
            Checkbox::new("queue-startup-start-game")
                .checked(params.start_game_enabled)
                .label(SharedString::from(ui_kit::t!("queue.params.start_game")))
                .on_change(
                    cx.listener(|this, checked: &bool, _, cx| this.set_start_game(*checked, cx)),
                )
                .into_any_element(),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(rows)
            .into_any_element()
    }

    fn fight_body(
        &self,
        params: &FightParams,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let times_on = params.times.is_some();
        let medicine_on = params.medicine > 0;
        let stone_on = params.stone > 0;

        let mut rows: Vec<AnyElement> = vec![
            field_label(theme, "queue.params.stage"),
            Input::new(&self.stage_input).w_full().into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-times")
                        .checked(times_on)
                        .label(SharedString::from(ui_kit::t!("queue.params.times")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_times_enabled(*checked, window, cx)
                        })),
                )
                .when(times_on, |this| {
                    this.child(div().w(px(80.)).child(Input::new(&self.times_input)))
                })
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-medicine")
                        .checked(medicine_on)
                        .label(SharedString::from(ui_kit::t!("queue.params.medicine")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_medicine_enabled(*checked, window, cx)
                        })),
                )
                .when(medicine_on, |this| {
                    this.child(div().w(px(80.)).child(Input::new(&self.medicine_input)))
                })
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-stone")
                        .checked(stone_on)
                        .label(SharedString::from(ui_kit::t!("queue.params.stone")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_stone_enabled(*checked, window, cx)
                        })),
                )
                .when(stone_on, |this| {
                    this.child(div().w(px(80.)).child(Input::new(&self.stone_input)))
                })
                .into_any_element(),
            field_label(theme, "queue.params.series"),
        ];

        let current = params.series.unwrap_or(0);
        let mut series = div().flex().flex_wrap().gap_1();
        for value in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, -1] {
            let label = match value {
                -1 => ui_kit::t!("queue.series.no_switch"),
                0 => ui_kit::t!("queue.series.auto"),
                value => value.to_string(),
            };
            series = series.child(choice_button(
                format!("queue-series-{value}"),
                label,
                current == value,
                theme,
                cx.listener(move |this, _, _, cx| this.set_series(value, cx)),
            ));
        }
        rows.push(series.into_any_element());

        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(rows)
            .into_any_element()
    }

    fn read_only_body(&self, kind: TaskType, spec: &TaskSpec, theme: &UiTheme) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .text_xs()
            .text_color(theme.color(Token::TextSecondary))
            .child(SharedString::from(self.queue_summary(kind, spec)))
            .child(
                div()
                    .text_color(theme.color(Token::TextTertiary))
                    .child(SharedString::from(ui_kit::t!("queue.read_only"))),
            )
            .into_any_element()
    }

    fn queue_summary(&self, _kind: TaskType, spec: &TaskSpec) -> String {
        match spec {
            TaskSpec::StartUp(params) => ui_kit::t!(
                "queue.summary.startup",
                params.client_type,
                queue_on_off(params.start_game_enabled)
            ),
            TaskSpec::Fight(params) => {
                let stage = if params.stage.is_empty() {
                    ui_kit::t!("queue.stage.empty")
                } else {
                    params.stage.clone()
                };
                let times = match params.times {
                    Some(times) => ui_kit::t!("queue.times.limited", times),
                    None => ui_kit::t!("queue.times.unlimited"),
                };
                ui_kit::t!("queue.summary.fight", stage, times)
            }
            TaskSpec::Infrast(params) => {
                let mode = match params.mode {
                    InfrastMode::Default => ui_kit::t!("queue.summary.infrast.default"),
                    InfrastMode::Rotation => ui_kit::t!("queue.summary.infrast.rotation"),
                };
                ui_kit::t!(
                    "queue.summary.infrast",
                    mode,
                    ui_kit::t!(drone_label_key(params.drones))
                )
            }
            TaskSpec::Recruit(params) => {
                let confirm = if params.confirm_four_star {
                    ui_kit::t!("queue.summary.recruit.confirm")
                } else {
                    ui_kit::t!("queue.summary.recruit.all")
                };
                ui_kit::t!("queue.summary.recruit", params.times, confirm)
            }
            TaskSpec::Mall(params) => ui_kit::t!(
                "queue.summary.mall",
                queue_on_off(params.only_buy_discount),
                queue_on_off(params.visit_friends)
            ),
            TaskSpec::Award(params) => ui_kit::t!(
                "queue.summary.award",
                queue_on_off(params.award),
                queue_on_off(params.mail)
            ),
        }
    }

    fn settings_page(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let card_bg = theme.color(Token::CardBg);
        let tertiary = theme.color(Token::TextTertiary);

        let mut sections: Vec<AnyElement> = Vec::new();
        sections.push(self.connection_section(theme, cx));

        let mut appearance =
            settings_card(theme, "settings.appearance", "settings.appearance.desc");
        appearance = appearance.child(
            div()
                .flex()
                .gap_2()
                .child(action_button(
                    "theme-light",
                    ui_kit::t!("settings.appearance.light"),
                    theme,
                    self.config
                        .as_ref()
                        .is_some_and(|config| config.ui.theme == ThemeMode::Light),
                    cx.listener(|this, _, _, cx| this.set_theme(ThemeMode::Light, cx)),
                ))
                .child(action_button(
                    "theme-dark",
                    ui_kit::t!("settings.appearance.dark"),
                    theme,
                    self.config
                        .as_ref()
                        .is_some_and(|config| config.ui.theme == ThemeMode::Dark),
                    cx.listener(|this, _, _, cx| this.set_theme(ThemeMode::Dark, cx)),
                )),
        );
        sections.push(appearance.into_any_element());

        let mut startup = settings_card(theme, "settings.startup", "settings.startup.desc");
        let autostart_file = self
            .autostart_path
            .as_ref()
            .map(|path| path.display().to_string());
        let autostart_label = match &autostart_file {
            Some(path) => ui_kit::t!("settings.startup.file", path.clone()),
            None => ui_kit::t!("settings.startup.unavailable"),
        };
        startup = startup.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.color(Token::TextPrimary))
                                .child(SharedString::from(ui_kit::t!(
                                    "settings.startup.autostart"
                                ))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(tertiary)
                                .child(SharedString::from(autostart_label)),
                        ),
                )
                .child(
                    Switch::new("autostart-switch")
                        .checked(self.autostart_enabled)
                        .disabled(self.autostart_path.is_none())
                        .on_change(
                            cx.listener(|this, enabled, _, cx| this.set_autostart(*enabled, cx)),
                        ),
                ),
        );
        if let Some(error) = &self.autostart_error {
            startup = startup.child(
                div()
                    .text_xs()
                    .text_color(theme.color(Token::Error))
                    .child(SharedString::from(error.clone())),
            );
        }
        sections.push(startup.into_any_element());

        sections.push(self.runtime_section(theme, cx));

        let mut body = div().flex().flex_col().gap_3().child(
            div()
                .text_2xl()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!("settings.title"))),
        );

        if let Some(error) = &self.save_error {
            body = body.child(
                div()
                    .p_2()
                    .rounded_md()
                    .bg(card_bg)
                    .border_1()
                    .border_color(theme.color(Token::Error))
                    .text_sm()
                    .text_color(theme.color(Token::Error))
                    .child(SharedString::from(ui_kit::t!(
                        "settings.connection.save_error",
                        error
                    ))),
            );
        }

        body.child(div().flex().flex_col().gap_3().children(sections))
            .child(
                div()
                    .text_xs()
                    .text_color(tertiary)
                    .child(SharedString::from(self.layout_path().unwrap_or_default())),
            )
            .id("settings-scroll")
            .size_full()
            .overflow_y_scroll()
            .into_any_element()
    }

    fn layout_path(&self) -> Option<String> {
        self.layout
            .as_ref()
            .map(|layout| layout.runtime_root.display().to_string())
    }

    fn connection_section(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let mut card = settings_card(theme, "settings.connection", "settings.connection.desc");

        card = card
            .child(field_label(theme, "settings.connection.adb"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(Input::new(&self.adb_input).flex_1())
                    .child(action_button(
                        "detect-adb",
                        ui_kit::t!("settings.connection.detect"),
                        theme,
                        false,
                        cx.listener(|this, _, window, cx| this.detect_adb(window, cx)),
                    )),
            )
            .when_some(self.detected.clone(), |this, message| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.color(Token::TextSecondary))
                        .child(SharedString::from(message)),
                )
            })
            .child(field_label(theme, "settings.connection.address"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(Input::new(&self.address_input).flex_1())
                    .child(action_button(
                        "toggle-history",
                        "▾",
                        theme,
                        false,
                        cx.listener(|this, _, _, cx| {
                            this.history_open = !this.history_open;
                            cx.notify();
                        }),
                    )),
            );

        let history = self
            .config
            .as_ref()
            .map(|config| config.connection.address_history.clone())
            .unwrap_or_default();

        if self.history_open {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.color(Token::TextSecondary))
                            .child(SharedString::from(ui_kit::t!(
                                "settings.connection.history"
                            ))),
                    )
                    .child(action_button(
                        "clear-history",
                        ui_kit::t!("settings.connection.history.clear"),
                        theme,
                        false,
                        cx.listener(|this, _, _, cx| this.clear_history(cx)),
                    )),
            );

            if history.is_empty() {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(theme.color(Token::TextTertiary))
                        .child(SharedString::from(ui_kit::t!(
                            "settings.connection.history.empty"
                        ))),
                );
            } else {
                let entries: Vec<AnyElement> = history
                    .into_iter()
                    .enumerate()
                    .map(|(index, address)| {
                        let label = address.clone();
                        div()
                            .id(SharedString::from(format!("history-{index}-{address}")))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_sm()
                            .hover(|style| style.bg(theme.color(Token::PanelBg)))
                            .child(SharedString::from(label))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_address(address.clone(), window, cx)
                            }))
                            .into_any_element()
                    })
                    .collect();
                card = card.child(div().flex().flex_col().children(entries));
            }
        }

        let touch = self
            .config
            .as_ref()
            .map(|config| config.connection.touch_mode)
            .unwrap_or_default();

        card = card
            .child(field_label(theme, "settings.connection.touch"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(touch_button(
                        "touch-maatouch",
                        "settings.connection.touch.maatouch",
                        TouchMode::Maatouch,
                        touch,
                        theme,
                        cx,
                    ))
                    .child(touch_button(
                        "touch-minitouch",
                        "settings.connection.touch.minitouch",
                        TouchMode::Minitouch,
                        touch,
                        theme,
                        cx,
                    ))
                    .child(touch_button(
                        "touch-adb",
                        "settings.connection.touch.adb",
                        TouchMode::Adb,
                        touch,
                        theme,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(action_button(
                        "connection-test",
                        ui_kit::t!("settings.connection.test"),
                        theme,
                        true,
                        cx.listener(|this, _, _, cx| {
                            if !matches!(this.probe, ProbeState::Running) {
                                this.start_probe(cx);
                            }
                        }),
                    ))
                    .when_some(self.probe_line(), |this, line| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(self.probe_color(theme))
                                .child(SharedString::from(line)),
                        )
                    }),
            );

        card.into_any_element()
    }

    fn probe_line(&self) -> Option<String> {
        match &self.probe {
            ProbeState::Idle => None,
            ProbeState::Running => Some(ui_kit::t!("settings.connection.test.running")),
            ProbeState::Failed(message) => {
                Some(ui_kit::t!("settings.connection.test.failure", message))
            }
            ProbeState::Success {
                resolution,
                elapsed,
            } => {
                let elapsed = controller::format_elapsed(*elapsed);
                match controller::resolution_text(*resolution) {
                    Some(resolution) => Some(ui_kit::t!(
                        "settings.connection.test.success",
                        resolution,
                        elapsed
                    )),
                    None => Some(ui_kit::t!(
                        "settings.connection.test.success_no_resolution",
                        elapsed
                    )),
                }
            }
        }
    }

    fn probe_color(&self, theme: &UiTheme) -> Hsla {
        match self.probe {
            ProbeState::Idle | ProbeState::Running => theme.color(Token::TextSecondary),
            ProbeState::Success { .. } => theme.color(Token::Success),
            ProbeState::Failed(_) => theme.color(Token::Error),
        }
    }

    fn runtime_section(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let mut card = settings_card(theme, "settings.runtime", "settings.runtime.desc");

        let (path, version, resources) = match &self.runtime {
            Some(RuntimeGate::Ready { version }) => (
                self.layout_path().unwrap_or_default(),
                version.clone(),
                self.layout
                    .as_ref()
                    .is_some_and(|layout| layout.resource_root().is_some()),
            ),
            Some(RuntimeGate::Blocked { path, .. }) => (path.clone(), "—".to_owned(), false),
            None => ("—".to_owned(), "—".to_owned(), false),
        };

        let resources_label = if resources {
            ui_kit::t!("settings.runtime.resources.ok")
        } else {
            ui_kit::t!("settings.runtime.resources.missing")
        };

        card = card
            .child(info_row(theme, "settings.runtime.path", &path))
            .child(info_row(theme, "settings.runtime.version", &version))
            .child(info_row(
                theme,
                "settings.runtime.resources",
                &resources_label,
            ))
            .child(action_button(
                "runtime-recheck",
                ui_kit::t!("settings.runtime.recheck"),
                theme,
                false,
                cx.listener(|this, _, _, cx| this.start_runtime_check(cx)),
            ));

        card.into_any_element()
    }

    fn blocked_page(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let Some(error) = &self.config_error else {
            return self.runtime_blocked_page(theme, cx);
        };

        let path = self
            .config_path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();

        blocked_layout(
            theme,
            ui_kit::t!("config.blocked.title"),
            ui_kit::t!("config.blocked.desc"),
            "config.blocked.path",
            &path,
            error,
            None,
            ui_kit::t!("config.blocked.retry"),
            cx.listener(|this, _, window, cx| this.retry_startup(window, cx)),
        )
    }

    fn runtime_blocked_page(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let path = self
            .layout
            .as_ref()
            .map(|layout| layout.runtime_root.display().to_string())
            .or_else(|| self.config_path.as_ref().map(|_| "—".to_owned()))
            .unwrap_or_default();
        let reason = self
            .layout_error
            .clone()
            .or_else(|| match &self.runtime {
                Some(RuntimeGate::Blocked { reason, .. }) => Some(reason.clone()),
                _ => None,
            })
            .unwrap_or_else(|| ui_kit::t!("runtime.blocked.desc"));

        let copied = self.copied_command;
        blocked_layout_with_install(
            theme,
            ui_kit::t!("runtime.blocked.title"),
            ui_kit::t!("runtime.blocked.desc"),
            &path,
            &reason,
            copied,
            cx.listener(|this, _, window, cx| this.retry_startup(window, cx)),
            cx.listener(|this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    RUNTIME_INSTALL_COMMAND.to_owned(),
                ));
                this.copied_command = true;
                cx.notify();
            }),
        )
    }

    fn checking_page(&self, theme: &UiTheme) -> AnyElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(theme.color(Token::TextSecondary))
            .child(SharedString::from(ui_kit::t!("runtime.checking")))
            .into_any_element()
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.stop_probe();
        if let Some(writer) = &self.writer {
            let _ = writer.flush();
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(writer) = &self.writer
            && let Some(error) = writer.take_error()
        {
            self.save_error = Some(error.to_string());
        }

        let theme = ui_kit::theme(cx).clone();

        let body: AnyElement = if self.config_error.is_some() {
            self.blocked_page(&theme, cx)
        } else {
            match &self.runtime {
                None => self.checking_page(&theme),
                Some(RuntimeGate::Blocked { .. }) => self.runtime_blocked_page(&theme, cx),
                Some(RuntimeGate::Ready { .. }) => div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(self.tab_bar(&theme, cx))
                    .child(self.content(&theme, cx))
                    .into_any_element(),
            }
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.color(Token::WindowBg))
            .text_color(theme.color(Token::TextPrimary))
            .font_family(UI_FONT_FAMILY)
            .when(self.decorations.draws_custom_titlebar(), |this| {
                this.child(self.titlebar(&theme, cx))
            })
            .child(body)
    }
}

fn window_button(
    id: &'static str,
    glyph: &'static str,
    hover_bg: Hsla,
    text: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .w(px(46.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.))
        .text_color(text)
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .child(glyph)
        .on_click(on_click)
        .into_any_element()
}

fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    theme: &UiTheme,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (bg, hover, text) = if primary {
        (
            theme.color(Token::Accent),
            theme.color(Token::AccentHover),
            theme.color(Token::TabActiveText),
        )
    } else {
        (
            theme.color(Token::PanelBg),
            theme.color(Token::TitlebarButtonHover),
            theme.color(Token::TextPrimary),
        )
    };

    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(bg)
        .text_color(text)
        .text_sm()
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
        .on_click(on_click)
        .into_any_element()
}

fn field_label(theme: &UiTheme, key: &str) -> AnyElement {
    div()
        .mt_1()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.color(Token::TextSecondary))
        .child(SharedString::from(ui_kit::t!(key)))
        .into_any_element()
}

fn info_row(theme: &UiTheme, key: &str, value: &str) -> AnyElement {
    div()
        .flex()
        .justify_between()
        .gap_3()
        .text_xs()
        .child(
            div()
                .text_color(theme.color(Token::TextSecondary))
                .child(SharedString::from(ui_kit::t!(key))),
        )
        .child(
            div()
                .flex_1()
                .text_right()
                .text_color(theme.color(Token::TextPrimary))
                .child(SharedString::from(value.to_owned())),
        )
        .into_any_element()
}

fn touch_button(
    id: &'static str,
    label_key: &'static str,
    mode: TouchMode,
    current: TouchMode,
    theme: &UiTheme,
    cx: &mut Context<Shell>,
) -> AnyElement {
    let active = mode == current;
    let bg = if active {
        theme.color(Token::Accent)
    } else {
        theme.color(Token::PanelBg)
    };
    let text = if active {
        theme.color(Token::TabActiveText)
    } else {
        theme.color(Token::TextPrimary)
    };
    let hover = theme.color(Token::AccentHover);

    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(bg)
        .text_color(text)
        .text_sm()
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(SharedString::from(ui_kit::t!(label_key)))
        .on_click(cx.listener(move |this, _, _, cx| this.set_touch_mode(mode, cx)))
        .into_any_element()
}

fn settings_card(theme: &UiTheme, title_key: &str, desc_key: &str) -> gpui::Div {
    div()
        .w_full()
        .p_4()
        .flex()
        .flex_col()
        .gap_2()
        .bg(theme.color(Token::CardBg))
        .border_1()
        .border_color(theme.color(Token::Border))
        .rounded_lg()
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!(title_key))),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme.color(Token::TextSecondary))
                .child(SharedString::from(ui_kit::t!(desc_key))),
        )
}

#[allow(clippy::too_many_arguments)]
fn blocked_layout(
    theme: &UiTheme,
    title: String,
    description: String,
    path_label_key: &str,
    path: &str,
    reason: &str,
    install: Option<&str>,
    retry_label: String,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let panel = div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(520.))
                .p_6()
                .flex()
                .flex_col()
                .gap_3()
                .bg(theme.color(Token::CardBg))
                .border_1()
                .border_color(theme.color(Token::Border))
                .rounded_lg()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme.color(Token::Error))
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.color(Token::TextSecondary))
                        .child(SharedString::from(description)),
                )
                .child(info_row(theme, path_label_key, path))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.color(Token::TextSecondary))
                                .child(SharedString::from(ui_kit::t!("runtime.blocked.reason"))),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(theme.color(Token::WindowBg))
                                .text_xs()
                                .text_color(theme.color(Token::Error))
                                .child(SharedString::from(reason.to_owned())),
                        ),
                )
                .when_some(install, |this, command| {
                    this.child(
                        div().flex().items_center().gap_2().child(
                            div()
                                .flex_1()
                                .p_2()
                                .rounded_sm()
                                .bg(theme.color(Token::WindowBg))
                                .font_family(ui_kit::MONO_FONT_FAMILY)
                                .text_sm()
                                .child(SharedString::from(command.to_owned())),
                        ),
                    )
                })
                .child(action_button(
                    "startup-retry",
                    retry_label,
                    theme,
                    true,
                    retry,
                )),
        );

    panel.into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn blocked_layout_with_install(
    theme: &UiTheme,
    title: String,
    description: String,
    path: &str,
    reason: &str,
    copied: bool,
    retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    copy: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let copy_label = if copied {
        ui_kit::t!("runtime.blocked.copied")
    } else {
        ui_kit::t!("runtime.blocked.copy")
    };

    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(560.))
                .p_6()
                .flex()
                .flex_col()
                .gap_3()
                .bg(theme.color(Token::CardBg))
                .border_1()
                .border_color(theme.color(Token::Border))
                .rounded_lg()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(theme.color(Token::Error))
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.color(Token::TextSecondary))
                        .child(SharedString::from(description)),
                )
                .child(info_row(theme, "runtime.blocked.path", path))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.color(Token::TextSecondary))
                                .child(SharedString::from(ui_kit::t!("runtime.blocked.reason"))),
                        )
                        .child(
                            div()
                                .p_2()
                                .rounded_sm()
                                .bg(theme.color(Token::WindowBg))
                                .text_xs()
                                .text_color(theme.color(Token::Error))
                                .child(SharedString::from(reason.to_owned())),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.color(Token::TextSecondary))
                        .child(SharedString::from(ui_kit::t!("runtime.blocked.install"))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .p_2()
                                .rounded_sm()
                                .bg(theme.color(Token::WindowBg))
                                .font_family(ui_kit::MONO_FONT_FAMILY)
                                .text_sm()
                                .child(SharedString::from(RUNTIME_INSTALL_COMMAND)),
                        )
                        .child(action_button(
                            "copy-install-command",
                            copy_label,
                            theme,
                            false,
                            copy,
                        )),
                )
                .child(action_button(
                    "startup-retry",
                    ui_kit::t!("runtime.blocked.retry"),
                    theme,
                    true,
                    retry,
                )),
        )
        .into_any_element()
}

fn choice_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    theme: &UiTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (bg, text) = if active {
        (
            theme.color(Token::Accent),
            theme.color(Token::TabActiveText),
        )
    } else {
        (theme.color(Token::PanelBg), theme.color(Token::TextPrimary))
    };
    let hover = theme.color(Token::AccentHover);

    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .bg(bg)
        .text_color(text)
        .text_xs()
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
        .on_click(on_click)
        .into_any_element()
}

fn queue_switch(
    id: impl Into<gpui::ElementId>,
    on: bool,
    theme: &UiTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let track = if on {
        theme.color(Token::SwitchOn)
    } else {
        theme.color(Token::SwitchOff)
    };
    let knob = theme.color(Token::CardBg);

    div()
        .id(id)
        .w(px(34.))
        .h(px(20.))
        .flex_none()
        .rounded_full()
        .bg(track)
        .flex()
        .items_center()
        .cursor_pointer()
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .bg(knob)
                .when(on, |this| this.ml(px(16.)))
                .when(!on, |this| this.ml(px(2.))),
        )
        .on_click(on_click)
        .into_any_element()
}

struct DragGhost {
    label: SharedString,
    bg: Hsla,
    text: Hsla,
}

impl Render for DragGhost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(self.bg)
            .text_sm()
            .text_color(self.text)
            .child(self.label.clone())
    }
}

fn card_name_key(kind: TaskType) -> &'static str {
    match kind {
        TaskType::StartUp => "queue.card.startup",
        TaskType::Fight => "queue.card.fight",
        TaskType::Infrast => "queue.card.infrast",
        TaskType::Recruit => "queue.card.recruit",
        TaskType::Mall => "queue.card.mall",
        TaskType::Award => "queue.card.award",
    }
}

fn drone_label_key(drones: DroneUse) -> &'static str {
    match drones {
        DroneUse::Money => "queue.drones.money",
        DroneUse::NotUse => "queue.drones.not_use",
        DroneUse::SyntheticJade => "queue.drones.synthetic_jade",
        DroneUse::CombatRecord => "queue.drones.combat_record",
        DroneUse::PureGold => "queue.drones.pure_gold",
        DroneUse::OriginStone => "queue.drones.origin_stone",
        DroneUse::Chip => "queue.drones.chip",
    }
}

fn queue_on_off(on: bool) -> String {
    if on {
        ui_kit::t!("queue.on")
    } else {
        ui_kit::t!("queue.off")
    }
}

fn clamp_number(text: &str, min: i32, max: i32) -> i32 {
    text.trim()
        .parse::<i64>()
        .map(|value| value.clamp(min as i64, max as i64) as i32)
        .unwrap_or(min)
}

fn tab_hover_text(active: bool, text: gpui::Hsla, accent: gpui::Hsla) -> gpui::Hsla {
    // Keep the active tab's label readable while the pointer is over it:
    // accent-on-accent would make the text disappear.
    if active { text } else { accent }
}

fn coming_page(
    theme: &UiTheme,
    title_key: &'static str,
    coming_key: &'static str,
    desc_key: &'static str,
) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .child(
            div()
                .text_3xl()
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(theme.color(Token::Accent))
                .child(SharedString::from(ui_kit::t!(coming_key))),
        )
        .child(
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .child(SharedString::from(ui_kit::t!(title_key))),
        )
        .child(
            div()
                .w(px(420.))
                .text_center()
                .text_sm()
                .text_color(theme.color(Token::TextSecondary))
                .child(SharedString::from(ui_kit::t!(desc_key))),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Hsla, rgb};

    #[test]
    fn active_tab_hover_keeps_its_text_color() {
        let text = Hsla::from(rgb(0xFFFFFF));
        let accent = Hsla::from(rgb(0x326CF3));
        assert_eq!(tab_hover_text(true, text, accent), text);
    }

    #[test]
    fn inactive_tab_hover_uses_the_accent() {
        let text = Hsla::from(rgb(0x000000));
        let accent = Hsla::from(rgb(0x326CF3));
        assert_eq!(tab_hover_text(false, text, accent), accent);
    }
}
