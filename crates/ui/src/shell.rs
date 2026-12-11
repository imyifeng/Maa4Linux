//! Main window shell: custom titlebar, startup gate, four tabs.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardItem, Context, Entity, Hsla, IntoElement,
    ParentElement, Render, ScrollDelta, ScrollEvent, ScrollHandle, SharedString, Styled,
    Subscription, Window, WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};
use maa::{
    AwardParams, CLIENT_TYPES, ConnectState, CoreConfig, DroneUse, FightParams, InfrastMode,
    InfrastParams, MallParams, RealCoreFactory, RecruitParams, Session, SessionEvent,
    StartUpParams, TaskSpec, TaskType, TouchMode,
};
use maa4linux::autostart;
use maa4linux::config::{Config, DEFAULT_DEBOUNCE, TaskConfig, ThemeMode};
use maa4linux::connect::{self, ConnectionReport, RUNTIME_INSTALL_COMMAND};
use maa4linux::paths::{Env, RuntimeLayout};
use maa4linux::runtime::{self, RealCoreLoader};
use ui_kit::widgets::{
    Checkbox, Disableable, IndexPath, Input, InputEvent, InputState, Notification, Root,
    SearchableVec, Select, SelectEvent, SelectState, Switch, WindowExt,
};
use ui_kit::{MONO_FONT_FAMILY, Token, UI_FONT_FAMILY, UiTheme};

use crate::controller::{self, CloseAction, LogLevel, RuntimeGate};
use crate::instance;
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
pub fn open(
    cx: &mut App,
    decorations: Decorations,
    startup: Startup,
    instance: Option<instance::Guard>,
    activations: Option<crossbeam_channel::Receiver<()>>,
) {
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
            let shell =
                cx.new(|cx| Shell::new(window, cx, decorations, startup, instance, activations));
            shell.update(cx, |this, cx| {
                this.start_runtime_check(cx);
                this.spawn_activation_pump(window, cx);
            });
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

/// Results from work a background thread did on behalf of the run controls.
enum RunSignal {
    ConnectRejected(String),
    RunStarted(Vec<i32>),
    RunRejected(String),
    StopRejected(String),
}

/// A dropdown whose items are already-localised labels.
type CardSelect = SelectState<SearchableVec<String>>;

/// A toast queued on the UI thread; `render` hands it to the notification
/// overlay, which is the only place a [`Window`] is available.
#[derive(Debug, Clone)]
enum Toast {
    Info(String),
    Error(String),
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
    recruit_times_input: Entity<InputState>,
    infrast_mode_select: Entity<CardSelect>,
    infrast_drone_select: Entity<CardSelect>,
    history_open: bool,
    detected: Option<String>,

    probe: ProbeState,
    probe_job: Option<ProbeJob>,

    /// One long-lived actor for the run controls; the connection test keeps
    /// spawning a transient one so it cannot disturb a run.
    session: Option<Session>,
    session_ready: bool,
    /// Bumped whenever a session is dropped, so its event pump stops.
    session_generation: u64,
    signals: crossbeam_channel::Sender<RunSignal>,
    signal_rx: crossbeam_channel::Receiver<RunSignal>,
    run: controller::RunReducer,
    /// The card whose parameters blocked the last start attempt.
    invalid_card: Option<TaskType>,
    start_error: Option<controller::StartError>,

    log: controller::LogBuffer,
    log_scroll: ScrollHandle,
    log_collapsed: bool,
    pending_toasts: Vec<Toast>,

    autostart_path: Option<PathBuf>,
    autostart_enabled: bool,
    autostart_error: Option<String>,

    copied_command: bool,
    /// The single-instance guard: dropping it removes the socket and pid file.
    instance: Option<instance::Guard>,
    /// Activation requests from later launches, polled by the GPUI task.
    activations: Option<crossbeam_channel::Receiver<()>>,
    /// The close-confirmation dialog is on screen.
    close_dialog_open: bool,
    /// The user confirmed; a background task waits for the stop to finish.
    close_pending: bool,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        decorations: Decorations,
        startup: Startup,
        instance: Option<instance::Guard>,
        activations: Option<crossbeam_channel::Receiver<()>>,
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

        let recruit = config
            .as_ref()
            .and_then(|config| {
                config
                    .tasks
                    .iter()
                    .find(|task| task.task_type == TaskType::Recruit.as_str())
            })
            .map(|task| TaskSpec::from_params(TaskType::Recruit, &task.params))
            .unwrap_or(TaskSpec::default_for(TaskType::Recruit));
        let recruit = match recruit {
            TaskSpec::Recruit(params) => params,
            _ => RecruitParams::default(),
        };
        let recruit_times_input =
            cx.new(|cx| InputState::new(window, cx).default_value(recruit.times.to_string()));

        let infrast = config
            .as_ref()
            .and_then(|config| {
                config
                    .tasks
                    .iter()
                    .find(|task| task.task_type == TaskType::Infrast.as_str())
            })
            .map(|task| TaskSpec::from_params(TaskType::Infrast, &task.params))
            .unwrap_or(TaskSpec::default_for(TaskType::Infrast));
        let infrast = match infrast {
            TaskSpec::Infrast(params) => params,
            _ => InfrastParams::default(),
        };
        let mode_labels = vec![
            ui_kit::t!("queue.summary.infrast.default"),
            ui_kit::t!("queue.summary.infrast.rotation"),
        ];
        let mode_index = match infrast.mode {
            InfrastMode::Default => 0,
            InfrastMode::Rotation => 1,
        };
        let infrast_mode_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(mode_labels),
                Some(IndexPath::new(mode_index)),
                window,
                cx,
            )
        });
        let drone_labels: Vec<String> = DroneUse::ALL
            .iter()
            .map(|drone| ui_kit::t!(drone_label_key(*drone)))
            .collect();
        let drone_index = DroneUse::ALL
            .iter()
            .position(|drone| *drone == infrast.drones)
            .unwrap_or(0);
        let infrast_drone_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(drone_labels),
                Some(IndexPath::new(drone_index)),
                window,
                cx,
            )
        });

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

        let recruit_subscription =
            cx.subscribe(&recruit_times_input, |this, _, event: &InputEvent, cx| {
                if matches!(
                    event,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    this.sync_recruit_input(cx);
                }
            });
        let infrast_mode_subscription = cx.subscribe(
            &infrast_mode_select,
            |this, state, event: &SelectEvent<SearchableVec<String>>, cx| {
                if matches!(event, SelectEvent::Confirm(Some(_))) {
                    let row = state
                        .read(cx)
                        .selected_index(cx)
                        .map(|path| path.row)
                        .unwrap_or(0);
                    let mode = if row == 1 {
                        InfrastMode::Rotation
                    } else {
                        InfrastMode::Default
                    };
                    this.set_infrast_mode(mode, cx);
                }
            },
        );
        let infrast_drone_subscription = cx.subscribe(
            &infrast_drone_select,
            |this, state, event: &SelectEvent<SearchableVec<String>>, cx| {
                if matches!(event, SelectEvent::Confirm(Some(_))) {
                    let row = state
                        .read(cx)
                        .selected_index(cx)
                        .map(|path| path.row)
                        .unwrap_or(0);
                    if let Some(drone) = DroneUse::ALL.get(row) {
                        this.set_infrast_drone(*drone, cx);
                    }
                }
            },
        );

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

        let (signals, signal_rx) = crossbeam_channel::unbounded();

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
            recruit_times_input,
            infrast_mode_select,
            infrast_drone_select,
            history_open: false,
            detected: None,
            probe: ProbeState::Idle,
            probe_job: None,
            session: None,
            session_ready: false,
            session_generation: 0,
            signals,
            signal_rx,
            run: controller::RunReducer::new(),
            invalid_card: None,
            start_error: None,
            log: controller::LogBuffer::new(),
            log_scroll: ScrollHandle::new(),
            log_collapsed: false,
            pending_toasts: Vec::new(),
            autostart_path,
            autostart_enabled,
            autostart_error: None,
            copied_command: false,
            instance,
            activations,
            close_dialog_open: false,
            close_pending: false,
            _subscriptions: {
                let mut subscriptions = vec![adb_subscription, address_subscription];
                subscriptions.extend(fight_subscriptions);
                subscriptions.push(recruit_subscription);
                subscriptions.push(infrast_mode_subscription);
                subscriptions.push(infrast_drone_subscription);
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
                self.push_card_inputs(window, cx);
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
        if self.run.is_locked() {
            return;
        }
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
        if self.run.is_locked() {
            return false;
        }
        let Some(task) = self.task_mut(kind) else {
            return false;
        };
        let old = task.params.clone();
        let mut spec = TaskSpec::from_params(kind, &old);
        edit(&mut spec);
        task.params = spec.merge_params(&old);
        self.schedule_save();
        self.invalid_card = None;
        self.start_error = None;
        true
    }

    fn set_enabled(&mut self, kind: TaskType, enabled: bool, cx: &mut Context<Self>) {
        if self.run.is_locked() {
            return;
        }
        let Some(task) = self.task_mut(kind) else {
            return;
        };
        if task.enabled == enabled {
            return;
        }
        task.enabled = enabled;
        self.schedule_save();
        self.invalid_card = None;
        self.start_error = None;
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

    fn set_recruit_confirm(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Recruit, move |spec| {
            if let TaskSpec::Recruit(params) = spec {
                params.confirm_four_star = checked;
            }
        }) {
            cx.notify();
        }
    }

    fn sync_recruit_input(&mut self, cx: &mut Context<Self>) {
        let text = self.recruit_times_input.read(cx).value().to_string();
        let times = recruit_times_from_text(&text);
        if self.edit_task(TaskType::Recruit, move |spec| {
            if let TaskSpec::Recruit(params) = spec {
                params.times = times;
            }
        }) {
            cx.notify();
        }
    }

    fn set_infrast_mode(&mut self, mode: InfrastMode, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Infrast, move |spec| {
            if let TaskSpec::Infrast(params) = spec {
                params.mode = mode;
            }
        }) {
            cx.notify();
        }
    }

    fn set_infrast_drone(&mut self, drones: DroneUse, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Infrast, move |spec| {
            if let TaskSpec::Infrast(params) = spec {
                params.drones = drones;
            }
        }) {
            cx.notify();
        }
    }

    fn move_facility(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Infrast, move |spec| {
            if let TaskSpec::Infrast(params) = spec {
                controller::move_facility(&mut params.facility, from, to);
            }
        }) {
            cx.notify();
        }
    }

    fn set_mall_discount(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Mall, move |spec| {
            if let TaskSpec::Mall(params) = spec {
                params.only_buy_discount = checked;
            }
        }) {
            cx.notify();
        }
    }

    fn set_mall_visit(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Mall, move |spec| {
            if let TaskSpec::Mall(params) = spec {
                params.visit_friends = checked;
            }
        }) {
            cx.notify();
        }
    }

    fn set_award_daily(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Award, move |spec| {
            if let TaskSpec::Award(params) = spec {
                params.award = checked;
            }
        }) {
            cx.notify();
        }
    }

    fn set_award_mail(&mut self, checked: bool, cx: &mut Context<Self>) {
        if self.edit_task(TaskType::Award, move |spec| {
            if let TaskSpec::Award(params) = spec {
                params.mail = checked;
            }
        }) {
            cx.notify();
        }
    }

    fn recruit_params(&self) -> RecruitParams {
        let Some(task) = self.config.as_ref().and_then(|config| {
            config
                .tasks
                .iter()
                .find(|task| task.task_type == TaskType::Recruit.as_str())
        }) else {
            return RecruitParams::default();
        };
        match TaskSpec::from_params(TaskType::Recruit, &task.params) {
            TaskSpec::Recruit(params) => params,
            _ => RecruitParams::default(),
        }
    }

    fn infrast_params(&self) -> InfrastParams {
        let Some(task) = self.config.as_ref().and_then(|config| {
            config
                .tasks
                .iter()
                .find(|task| task.task_type == TaskType::Infrast.as_str())
        }) else {
            return InfrastParams::default();
        };
        match TaskSpec::from_params(TaskType::Infrast, &task.params) {
            TaskSpec::Infrast(params) => params,
            _ => InfrastParams::default(),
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

    fn push_card_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        let recruit = self.recruit_params();
        self.set_input(
            &self.recruit_times_input,
            recruit.times.to_string(),
            window,
            cx,
        );

        let infrast = self.infrast_params();
        let mode_index = match infrast.mode {
            InfrastMode::Default => 0,
            InfrastMode::Rotation => 1,
        };
        self.infrast_mode_select.update(cx, |state, cx| {
            state.set_selected_index(Some(IndexPath::new(mode_index)), window, cx);
        });
        let drone_index = DroneUse::ALL
            .iter()
            .position(|drone| *drone == infrast.drones)
            .unwrap_or(0);
        self.infrast_drone_select.update(cx, |state, cx| {
            state.set_selected_index(Some(IndexPath::new(drone_index)), window, cx);
        });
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
        if self.run.is_locked() {
            return;
        }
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

    // --- run controls ---------------------------------------------------

    fn start_run(&mut self, cx: &mut Context<Self>) {
        let runtime_ready = matches!(self.runtime, Some(RuntimeGate::Ready { .. }));
        let address = self.address_input.read(cx).value().trim().to_owned();
        let plan = self
            .config
            .as_ref()
            .map(|config| controller::QueuePlan::from_tasks(&config.tasks))
            .unwrap_or_default();

        self.start_error = None;
        let input = controller::StartInput {
            runtime_ready,
            address: &address,
            plan,
        };
        match self.run.start(input) {
            Ok(command) => {
                self.invalid_card = None;
                self.log.push(LogLevel::Info, ui_kit::t!("queue.log.start"));
                self.pending_toasts
                    .push(Toast::Info(ui_kit::t!("queue.toast.started")));
                self.execute(command, cx);
            }
            Err(error) => {
                self.invalid_card = match &error {
                    controller::StartError::InvalidTask { task, .. } => Some(*task),
                    _ => None,
                };
                if self.invalid_card.is_some() {
                    self.expanded = self.invalid_card;
                }
                let message = start_error_text(&error);
                self.log.push(LogLevel::Warn, message.clone());
                self.pending_toasts.push(Toast::Error(message));
                self.start_error = Some(error);
            }
        }
        cx.notify();
    }

    fn stop_run(&mut self, cx: &mut Context<Self>) {
        if let Some(command) = self.run.request_stop(Instant::now()) {
            self.log.push(LogLevel::Info, ui_kit::t!("queue.log.stop"));
            self.pending_toasts
                .push(Toast::Info(ui_kit::t!("queue.toast.stopping")));
            self.execute(command, cx);
        }
        cx.notify();
    }

    /// Keep reducer, log and toast in step for a failed connection/start.
    fn note_connect_failed(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        let active = self.run.state().is_active();
        self.run.connect_failed(reason.clone());
        if active {
            self.log.push(
                LogLevel::Error,
                ui_kit::t!("queue.log.connect_failed", &reason),
            );
            self.pending_toasts.push(Toast::Error(ui_kit::t!(
                "queue.toast.connect_failed",
                &reason
            )));
        }
    }

    fn note_init_failed(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.log.push(
            LogLevel::Error,
            ui_kit::t!("queue.log.init_failed", &reason),
        );
        self.pending_toasts
            .push(Toast::Error(ui_kit::t!("queue.toast.init_failed", &reason)));
        self.run.init_failed(reason);
    }

    fn execute(&mut self, command: controller::RunCommand, cx: &mut Context<Self>) {
        match command {
            controller::RunCommand::Connect => {
                if self.session.is_none() {
                    self.open_session(cx);
                }
                if self.session_ready {
                    self.send_connect(cx);
                }
            }
            controller::RunCommand::Run(tasks) => self.send_run(tasks),
            controller::RunCommand::Stop => self.send_stop(cx),
        }
        cx.notify();
    }
    fn open_session(&mut self, cx: &mut Context<Self>) {
        let (Some(config), Some(layout)) = (self.config.clone(), self.layout.clone()) else {
            self.run
                .init_failed(ui_kit::t!("queue.error.runtime_missing"));
            return;
        };
        let (Some(lib_path), Some(resource_root)) = (layout.core_lib(), layout.resource_root())
        else {
            self.run
                .init_failed(ui_kit::t!("queue.error.runtime_missing"));
            return;
        };
        let resource_parent = resource_root
            .parent()
            .unwrap_or(&layout.runtime_root)
            .to_path_buf();

        self.session = Some(Session::spawn(Box::new(RealCoreFactory::new(CoreConfig {
            lib_path,
            resource_parent,
            user_dir: layout.user_dir(),
            cpu_ocr: config.core.cpu_ocr,
            kill_adb_on_exit: config.connection.kill_adb_on_exit,
        }))));
        self.session_ready = false;
        self.session_generation += 1;
        self.spawn_event_pump(cx);
    }

    fn spawn_event_pump(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let events = session.events().clone();
        let signals = self.signal_rx.clone();
        let generation = self.session_generation;

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROBE_POLL).await;
                let mut keep_going = true;
                let updated = this.update(cx, |this, cx| {
                    if this.session_generation != generation || this.session.is_none() {
                        keep_going = false;
                        return;
                    }
                    this.drain_session_events(&events, &signals, cx);
                });
                if updated.is_err() || !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn drain_session_events(
        &mut self,
        events: &crossbeam_channel::Receiver<SessionEvent>,
        signals: &crossbeam_channel::Receiver<RunSignal>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        // Acknowledgements first: they carry the task ids the core events are
        // mapped against.
        while let Ok(signal) = signals.try_recv() {
            changed = true;
            match signal {
                RunSignal::ConnectRejected(reason) => self.note_connect_failed(reason),
                RunSignal::RunStarted(ids) => self.run.run_started(ids),
                RunSignal::RunRejected(reason) => self.run.run_rejected(reason),
                RunSignal::StopRejected(reason) => self.run.stop_rejected(reason),
            }
        }

        for _ in 0..64 {
            let Ok(event) = events.try_recv() else {
                break;
            };
            changed = true;
            match event {
                SessionEvent::Ready { .. } => {
                    self.session_ready = true;
                    if self.run.state() == controller::RunState::Connecting {
                        self.send_connect(cx);
                    }
                }
                SessionEvent::InitFailed { reason } => {
                    self.note_init_failed(reason);
                    self.drop_session();
                }
                SessionEvent::State(ConnectState::Connected { .. }) => {
                    if let Some(command) = self.run.connected() {
                        self.execute(command, cx);
                    }
                }
                SessionEvent::State(ConnectState::Failed { reason }) => {
                    self.note_connect_failed(reason.to_string());
                }
                SessionEvent::State(_) => {}
                SessionEvent::Core(event) => {
                    self.run.core_event(&event);
                    if let Some((level, text)) = controller::core_event_log(&event) {
                        self.log.push(level, text);
                        if self.log.is_following() {
                            self.log_scroll.scroll_to_bottom();
                        }
                    }
                }
                SessionEvent::Run(outcome) => self.run.outcome(outcome),
                SessionEvent::Closed => {
                    self.session = None;
                    self.session_ready = false;
                    self.session_generation += 1;
                    self.run.session_closed();
                }
            }
        }

        if self.run.poll_stop_timeout(Instant::now()).is_some() {
            changed = true;
        }

        if changed {
            cx.notify();
        }
    }

    /// Forget a session whose actor already stopped.
    fn drop_session(&mut self) {
        self.session = None;
        self.session_ready = false;
        self.session_generation += 1;
    }

    /// Tear the actor down without blocking the UI thread.
    fn abort_session(&mut self) {
        self.session_ready = false;
        self.session_generation += 1;
        if let Some(mut session) = self.session.take() {
            std::thread::spawn(move || session.shutdown());
        }
    }

    /// Rebuild the actor after a stop that never finished.
    fn recover_session(&mut self, cx: &mut Context<Self>) {
        self.abort_session();
        self.run.recover();
        cx.notify();
    }

    fn send_connect(&mut self, cx: &mut Context<Self>) {
        let Some(config) = self.config.clone() else {
            self.run
                .init_failed(ui_kit::t!("queue.error.runtime_missing"));
            return;
        };
        let Some(session) = &self.session else {
            self.run.session_closed();
            return;
        };

        let mut form = config.connection.clone();
        form.adb_path = self.adb_input.read(cx).value().trim().to_owned();
        form.address = self.address_input.read(cx).value().trim().to_owned();
        let request = form.connect_request();

        match session.connect(request, config.connection.timeout) {
            Ok(ack) => {
                let signals = self.signals.clone();
                std::thread::spawn(move || {
                    if let Ok(Err(failure)) = ack.recv() {
                        let _ = signals.send(RunSignal::ConnectRejected(failure.to_string()));
                    }
                });
            }
            Err(_) => self
                .run
                .init_failed(ui_kit::t!("queue.error.session_closed")),
        }
    }

    fn send_run(&mut self, tasks: Vec<TaskSpec>) {
        let Some(session) = &self.session else {
            self.run
                .run_rejected(ui_kit::t!("queue.error.session_closed"));
            return;
        };
        match session.run(tasks) {
            Ok(ack) => {
                let signals = self.signals.clone();
                std::thread::spawn(move || match ack.recv() {
                    Ok(Ok(started)) => {
                        let _ = signals.send(RunSignal::RunStarted(started.task_ids));
                    }
                    Ok(Err(error)) => {
                        let _ = signals.send(RunSignal::RunRejected(error.to_string()));
                    }
                    Err(_) => {
                        let _ = signals.send(RunSignal::RunRejected(ui_kit::t!(
                            "queue.error.session_closed"
                        )));
                    }
                });
            }
            Err(_) => self
                .run
                .run_rejected(ui_kit::t!("queue.error.session_closed")),
        }
    }

    fn send_stop(&mut self, _cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            self.run.session_closed();
            return;
        };
        let connecting = matches!(session.state(), ConnectState::Connecting { .. });
        if connecting {
            // `AsstStop` only stops a task chain; the only way to abort a
            // connection attempt is to drop the actor.
            self.abort_session();
            self.run.session_closed();
            return;
        }
        match session.stop() {
            Ok(ack) => {
                let signals = self.signals.clone();
                std::thread::spawn(move || {
                    if let Ok(Err(error)) = ack.recv() {
                        let _ = signals.send(RunSignal::StopRejected(error.to_string()));
                    }
                });
            }
            Err(_) => self
                .run
                .stop_rejected(ui_kit::t!("queue.error.session_closed")),
        }
    }

    /// Poll activation requests from later launches and bring this window
    /// forward. Wayland compositors may refuse the focus request; activation
    /// is best effort and only logged.
    fn spawn_activation_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(activations) = self.activations.take() else {
            return;
        };
        cx.spawn_in(&*window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PROBE_POLL).await;
                if activations.try_recv().is_err() {
                    continue;
                }
                while activations.try_recv().is_ok() {}
                eprintln!("info: instance: activating the running window");
                let activated = this.update_in(cx, |_this, window, _cx| {
                    window.activate_window();
                });
                if activated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_pending || self.close_dialog_open {
            return;
        }
        if controller::close_action(self.run.state()) == CloseAction::Confirm {
            self.open_close_dialog(window, cx);
            return;
        }
        self.exit_now(window, cx);
    }

    /// Ask before a run is stopped and the window goes away.
    fn open_close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_dialog_open = true;
        let shell = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let confirm = shell.clone();
            let cancel = shell.clone();
            dialog
                .confirm()
                .title(ui_kit::t!("app.close.title"))
                .description(ui_kit::t!("app.close.body"))
                .ok_text(ui_kit::t!("app.close.confirm"))
                .cancel_text(ui_kit::t!("app.close.cancel"))
                .on_ok(move |_, window, cx| {
                    confirm.update(cx, |this, cx| this.begin_closing(window, cx));
                    true
                })
                .on_cancel(move |_, _, cx| {
                    // Cancelling leaves the run untouched.
                    cancel.update(cx, |this, _| this.close_dialog_open = false);
                    true
                })
        });
    }

    /// Stop the run, wait for `AsstStop` within the usual 30-second budget,
    /// then shut the session down and close the window.
    fn begin_closing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_pending {
            return;
        }
        self.close_dialog_open = false;
        self.close_pending = true;
        self.stop_run(cx);
        let deadline = Instant::now() + controller::STOP_TIMEOUT;
        cx.spawn_in(&*window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PROBE_POLL).await;
                let done = match this.update(cx, |this, _cx| {
                    // `Idle` covers a completed stop, a rejected connection or
                    // an actor that already ended; the deadline covers a stop
                    // the core never acknowledged.
                    !this.run.state().is_active() || Instant::now() >= deadline
                }) {
                    Ok(done) => done,
                    Err(_) => return,
                };
                if done {
                    let _ = this.update_in(cx, |this, window, cx| this.exit_now(window, cx));
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn exit_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_probe();
        self.session_generation += 1;
        if let Some(mut session) = self.session.take() {
            session.shutdown();
        }
        if let Some(writer) = &self.writer
            && let Err(error) = writer.flush()
        {
            eprintln!("warn: {error}");
        }
        // Drop the guard so the socket and pid file disappear with the window.
        self.instance = None;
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
            .into_any_element()
    }

    fn clear_log(&mut self, cx: &mut Context<Self>) {
        self.log.clear();
        self.log_scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn copy_log(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.log.to_text()));
        cx.notify();
    }

    fn back_to_log_bottom(&mut self, cx: &mut Context<Self>) {
        self.log.scroll_to_bottom();
        self.log_scroll.scroll_to_bottom();
        cx.notify();
    }

    fn log_panel(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let collapsed = self.log_collapsed;
        let rows: Vec<AnyElement> = self.log.lines().map(|line| log_row(line, theme)).collect();

        let header = div()
            .id("queue-log-header")
            .flex_none()
            .h(px(28.))
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .bg(theme.color(Token::PanelBg))
            .border_b_1()
            .border_color(theme.color(Token::Border))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.color(Token::TextPrimary))
                    .child(SharedString::from(ui_kit::t!("queue.log.title"))),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(theme.color(Token::TextTertiary))
                    .child(SharedString::from(format!("{}", self.log.len()))),
            )
            .child(div().flex_1())
            .when(self.log.is_overflowed(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.color(Token::LogWarn))
                        .child(SharedString::from(ui_kit::t!(
                            "queue.log.dropped",
                            self.log.dropped()
                        ))),
                )
            })
            .when(!self.log.is_following(), |this| {
                this.child(log_button(
                    "queue-log-bottom",
                    ui_kit::t!("queue.log.bottom"),
                    theme,
                    cx.listener(|this, _, _, cx| this.back_to_log_bottom(cx)),
                ))
            })
            .child(log_button(
                "queue-log-copy",
                ui_kit::t!("queue.log.copy"),
                theme,
                cx.listener(|this, _, _, cx| this.copy_log(cx)),
            ))
            .child(log_button(
                "queue-log-clear",
                ui_kit::t!("queue.log.clear"),
                theme,
                cx.listener(|this, _, _, cx| this.clear_log(cx)),
            ))
            .child(log_button(
                "queue-log-fold",
                ui_kit::t!(if collapsed {
                    "queue.log.expand"
                } else {
                    "queue.log.collapse"
                }),
                theme,
                cx.listener(|this, _, _, cx| {
                    this.log_collapsed = !this.log_collapsed;
                    cx.notify();
                }),
            ));

        let body = div()
            .id("queue-log-body")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.log_scroll)
            .font_family(MONO_FONT_FAMILY)
            .p_1()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = match &event.delta {
                    ScrollDelta::Pixels(delta) => delta.y,
                    ScrollDelta::Lines(delta) => px(delta.y * 18.0),
                };
                if delta > px(0.) && this.log.is_following() {
                    this.log.pause_follow();
                    cx.notify();
                }
            }))
            .when(self.log.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.color(Token::TextTertiary))
                        .child(SharedString::from(ui_kit::t!("queue.log.empty"))),
                )
            })
            .children(rows)
            .when(self.log.is_overflowed(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .pt_1()
                        .text_size(px(10.))
                        .text_color(theme.color(Token::LogWarn))
                        .child(SharedString::from(ui_kit::t!(
                            "queue.log.dropped",
                            self.log.dropped()
                        ))),
                )
            });

        div()
            .id("queue-log")
            .flex_none()
            .w_full()
            .px_4()
            .pb_2()
            .child(
                div()
                    .id("queue-log-frame")
                    .h(px(if collapsed { 32. } else { 160. }))
                    .w_full()
                    .flex()
                    .flex_col()
                    .bg(theme.color(Token::CardBg))
                    .border_1()
                    .border_color(theme.color(Token::Border))
                    .rounded_md()
                    .overflow_hidden()
                    .child(header)
                    .when(!collapsed, |this| this.child(body)),
            )
            .into_any_element()
    }

    fn run_bar(&self, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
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

        let state = self.run.state();
        let status = run_status_text(&self.run);
        let locked = self.run.is_locked();

        let message = self
            .start_error
            .as_ref()
            .map(start_error_text)
            .or_else(|| self.run.notice().map(run_notice_text));

        let can_stop = matches!(
            state,
            controller::RunState::Connecting | controller::RunState::Running
        );
        let stop = div()
            .id("queue-stop")
            .px_4()
            .py_1()
            .rounded_md()
            .bg(theme.color(Token::PanelBg))
            .text_sm()
            .text_color(if can_stop {
                theme.color(Token::TextPrimary)
            } else {
                theme.color(Token::TextTertiary)
            })
            .when(can_stop, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(theme.color(Token::TitlebarButtonHover)))
                    .on_click(cx.listener(|this, _, _, cx| this.stop_run(cx)))
            })
            .child(SharedString::from(ui_kit::t!("queue.stop")));

        let can_start = state == controller::RunState::Idle && !locked;
        let start = div()
            .id("queue-start")
            .px_4()
            .py_1()
            .rounded_md()
            .bg(if can_start {
                theme.color(Token::Accent)
            } else {
                theme.color(Token::Border)
            })
            .text_color(if can_start {
                theme.color(Token::TabActiveText)
            } else {
                theme.color(Token::TextTertiary)
            })
            .text_sm()
            .when(can_start, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(theme.color(Token::AccentHover)))
                    .on_click(cx.listener(|this, _, _, cx| this.start_run(cx)))
            })
            .child(SharedString::from(ui_kit::t!("queue.start")));

        let rebuild = div()
            .id("queue-rebuild")
            .px_2()
            .py_1()
            .rounded_md()
            .text_xs()
            .text_color(theme.color(Token::Error))
            .cursor_pointer()
            .hover(|style| style.bg(theme.color(Token::TitlebarButtonHover)))
            .on_click(cx.listener(|this, _, _, cx| this.recover_session(cx)))
            .child(SharedString::from(ui_kit::t!("queue.rebuild")));

        div()
            .flex_none()
            .w_full()
            .px_4()
            .pb_4()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(message, |this, message| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(theme.color(Token::Error))
                                .child(SharedString::from(message)),
                        )
                        .when(self.run.needs_recovery(), |this| this.child(rebuild)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    // Keep status and pending on one row. A nested column here
                    // makes gpui lay the footer out against the content height,
                    // leaving paint and click hitboxes ~35px apart at 800x600.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.color(Token::TextPrimary))
                                    .child(SharedString::from(status)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.color(Token::TextTertiary))
                                    .child(SharedString::from(pending)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(state.is_active(), |this| this.child(stop))
                            .child(start),
                    ),
            )
            .into_any_element()
    }

    fn queue_card(&self, task: &TaskConfig, theme: &UiTheme, cx: &mut Context<Self>) -> AnyElement {
        let Some(kind) = TaskType::parse(&task.task_type) else {
            return div().into_any_element();
        };
        let spec = TaskSpec::from_params(kind, &task.params);
        let enabled = task.enabled;
        let locked = self.run.is_locked();
        let invalid = self.invalid_card == Some(kind);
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
                locked,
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
                    .when(!locked, |this| {
                        this.cursor_pointer()
                            .hover(move |style| style.bg(hover_bg))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_expanded(kind, cx)),
                            )
                    })
                    .child(SharedString::from(gear)),
            );

        let ghost_label = SharedString::from(ui_kit::t!(card_name_key(kind)));
        let ghost_bg = theme.color(Token::CardBg);
        let ghost_text = theme.color(Token::TextPrimary);
        let mut header = header;
        if !locked {
            header = header.on_drag(kind, move |_, _, _, cx| {
                cx.new(|_| DragGhost {
                    label: ghost_label.clone(),
                    bg: ghost_bg,
                    text: ghost_text,
                })
            });
        }

        let mut card = div()
            .id(SharedString::from(format!("queue-card-{}", kind.as_str())))
            .w_full()
            .flex_none()
            .bg(theme.color(Token::CardBg))
            .border_1()
            .border_color(if invalid {
                theme.color(Token::Error)
            } else {
                theme.color(Token::Border)
            })
            .rounded_lg()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(header);
        if !locked {
            card = card.on_drop(
                cx.listener(move |this, from: &TaskType, _, cx| this.move_task(*from, kind, cx)),
            );
        }

        if expanded {
            card = card.child(self.queue_card_body(&spec, theme, cx));
        }

        card.into_any_element()
    }

    fn queue_card_body(
        &self,
        spec: &TaskSpec,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match spec {
            TaskSpec::StartUp(params) => self.startup_body(params, theme, cx),
            TaskSpec::Fight(params) => self.fight_body(params, theme, cx),
            TaskSpec::Infrast(params) => self.infrast_body(params, theme, cx),
            TaskSpec::Recruit(params) => self.recruit_body(params, theme, cx),
            TaskSpec::Mall(params) => self.mall_body(params, theme, cx),
            TaskSpec::Award(params) => self.award_body(params, theme, cx),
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
        let locked = self.run.is_locked();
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
                .disabled(locked)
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
        let locked = self.run.is_locked();

        let mut rows: Vec<AnyElement> = vec![
            field_label(theme, "queue.params.stage"),
            Input::new(&self.stage_input)
                .w_full()
                .disabled(locked)
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-times")
                        .checked(times_on)
                        .disabled(locked)
                        .label(SharedString::from(ui_kit::t!("queue.params.times")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_times_enabled(*checked, window, cx)
                        })),
                )
                .when(times_on, |this| {
                    this.child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.times_input).disabled(locked)),
                    )
                })
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-medicine")
                        .checked(medicine_on)
                        .disabled(locked)
                        .label(SharedString::from(ui_kit::t!("queue.params.medicine")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_medicine_enabled(*checked, window, cx)
                        })),
                )
                .when(medicine_on, |this| {
                    this.child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.medicine_input).disabled(locked)),
                    )
                })
                .into_any_element(),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Checkbox::new("queue-fight-stone")
                        .checked(stone_on)
                        .disabled(locked)
                        .label(SharedString::from(ui_kit::t!("queue.params.stone")))
                        .on_change(cx.listener(|this, checked: &bool, window, cx| {
                            this.set_stone_enabled(*checked, window, cx)
                        })),
                )
                .when(stone_on, |this| {
                    this.child(
                        div()
                            .w(px(80.))
                            .child(Input::new(&self.stone_input).disabled(locked)),
                    )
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

    fn recruit_body(
        &self,
        params: &RecruitParams,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = self.run.is_locked();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(field_label(theme, "queue.card.recruit.times"))
            .child(
                div()
                    .w(px(80.))
                    .child(Input::new(&self.recruit_times_input).disabled(locked)),
            )
            .child(
                Checkbox::new("queue-recruit-confirm")
                    .checked(params.confirm_four_star)
                    .disabled(locked)
                    .label(SharedString::from(ui_kit::t!(
                        "queue.card.recruit.confirm_four"
                    )))
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.set_recruit_confirm(*checked, cx)
                    })),
            )
            .into_any_element()
    }

    fn infrast_body(
        &self,
        params: &InfrastParams,
        theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = self.run.is_locked();
        let panel_bg = theme.color(Token::PanelBg);
        let primary = theme.color(Token::TextPrimary);
        let tertiary = theme.color(Token::TextTertiary);

        let mut rows: Vec<AnyElement> = vec![
            field_label(theme, "queue.card.infrast.mode"),
            div()
                .w(px(180.))
                .child(Select::new(&self.infrast_mode_select).disabled(locked))
                .into_any_element(),
            field_label(theme, "queue.card.infrast.facility"),
            div()
                .text_xs()
                .text_color(tertiary)
                .child(SharedString::from(ui_kit::t!(
                    "queue.card.infrast.facility.hint"
                )))
                .into_any_element(),
        ];

        for (index, facility) in params.facility.iter().enumerate() {
            let label = SharedString::from(facility_label(facility));
            let mut row = div()
                .id(SharedString::from(format!("queue-facility-{index}")))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(panel_bg)
                .child(
                    div()
                        .text_xs()
                        .text_color(tertiary)
                        .child(SharedString::from("\u{28ff}\u{28ff}")),
                )
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(primary)
                        .child(label.clone()),
                );
            if !locked {
                let ghost_label = label;
                let ghost_bg = theme.color(Token::CardBg);
                let ghost_text = theme.color(Token::TextPrimary);
                row = row
                    .cursor_pointer()
                    .on_drag(FacilityDrag { index }, move |_, _, _, cx| {
                        cx.new(|_| DragGhost {
                            label: ghost_label.clone(),
                            bg: ghost_bg,
                            text: ghost_text,
                        })
                    })
                    .on_drop(cx.listener(move |this, from: &FacilityDrag, _, cx| {
                        this.move_facility(from.index, index, cx)
                    }));
            }
            rows.push(row.into_any_element());
        }

        rows.push(field_label(theme, "queue.card.infrast.drones"));
        rows.push(
            div()
                .w(px(180.))
                .child(Select::new(&self.infrast_drone_select).disabled(locked))
                .into_any_element(),
        );

        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(rows)
            .into_any_element()
    }

    fn mall_body(
        &self,
        params: &MallParams,
        _theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = self.run.is_locked();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("queue-mall-discount")
                    .checked(params.only_buy_discount)
                    .disabled(locked)
                    .label(SharedString::from(ui_kit::t!("queue.card.mall.discount")))
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.set_mall_discount(*checked, cx)
                    })),
            )
            .child(
                Checkbox::new("queue-mall-visit")
                    .checked(params.visit_friends)
                    .disabled(locked)
                    .label(SharedString::from(ui_kit::t!("queue.card.mall.visit")))
                    .on_change(
                        cx.listener(|this, checked: &bool, _, cx| {
                            this.set_mall_visit(*checked, cx)
                        }),
                    ),
            )
            .into_any_element()
    }

    fn award_body(
        &self,
        params: &AwardParams,
        _theme: &UiTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locked = self.run.is_locked();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                Checkbox::new("queue-award-daily")
                    .checked(params.award)
                    .disabled(locked)
                    .label(SharedString::from(ui_kit::t!("queue.card.award.daily")))
                    .on_change(cx.listener(|this, checked: &bool, _, cx| {
                        this.set_award_daily(*checked, cx)
                    })),
            )
            .child(
                Checkbox::new("queue-award-mail")
                    .checked(params.mail)
                    .disabled(locked)
                    .label(SharedString::from(ui_kit::t!("queue.card.award.mail")))
                    .on_change(
                        cx.listener(|this, checked: &bool, _, cx| {
                            this.set_award_mail(*checked, cx)
                        }),
                    ),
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
                    InfrastMode::Default => ui_kit::t!("queue.summary.infrast.mode.default"),
                    InfrastMode::Rotation => ui_kit::t!("queue.summary.infrast.mode.rotation"),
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
        self.session_generation += 1;
        if let Some(mut session) = self.session.take() {
            session.shutdown();
        }
        if let Some(writer) = &self.writer {
            let _ = writer.flush();
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for toast in std::mem::take(&mut self.pending_toasts) {
            let note = match toast {
                Toast::Info(message) => Notification::info(message),
                Toast::Error(message) => Notification::error(message),
            };
            window.push_notification(note, cx);
        }

        // Reaching the bottom by hand clears the paused state, so the next
        // line follows again without the user pressing the button.
        if !self.log.is_following()
            && self.log_scroll.offset().y <= self.log_scroll.max_offset().y + px(1.)
        {
            self.log.scroll_to_bottom();
        }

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
                    .when(self.tab == Tab::OneKey, |this| {
                        this.child(self.log_panel(&theme, cx))
                            .child(self.run_bar(&theme, cx))
                    })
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

fn log_button(
    id: &'static str,
    label: String,
    theme: &UiTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .h(px(20.))
        .px_2()
        .flex()
        .items_center()
        .rounded_md()
        .text_size(px(11.))
        .text_color(theme.color(Token::TextSecondary))
        .cursor_pointer()
        .hover(|style| style.bg(theme.color(Token::TitlebarButtonHover)))
        .child(SharedString::from(label))
        .on_click(on_click)
        .into_any_element()
}

fn log_row(line: &controller::LogLine, theme: &UiTheme) -> AnyElement {
    let color = match line.level() {
        LogLevel::Info => Token::LogInfo,
        LogLevel::Warn => Token::LogWarn,
        LogLevel::Error => Token::LogError,
    };

    div()
        .flex_none()
        .w_full()
        .flex()
        .items_start()
        .gap_2()
        .text_size(px(11.))
        .child(
            div()
                .flex_none()
                .text_color(theme.color(Token::TextTertiary))
                .child(SharedString::from(line.time().to_owned())),
        )
        .child(
            div()
                .flex_none()
                .w(px(38.))
                .text_color(theme.color(color))
                .child(SharedString::from(line.level().as_str())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(theme.color(Token::TextPrimary))
                .child(SharedString::from(line.text().to_owned())),
        )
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
    locked: bool,
    theme: &UiTheme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let track = if locked {
        theme.color(Token::Border)
    } else if on {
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
        .when(!locked, |this| this.cursor_pointer().on_click(on_click))
        .child(
            div()
                .size(px(16.))
                .rounded_full()
                .bg(knob)
                .when(on, |this| this.ml(px(16.)))
                .when(!on, |this| this.ml(px(2.))),
        )
        .into_any_element()
}

#[derive(Clone)]
struct FacilityDrag {
    index: usize,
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

fn run_status_text(run: &controller::RunReducer) -> String {
    match run.state() {
        controller::RunState::Idle => {
            if run.needs_recovery() {
                ui_kit::t!("queue.status.recovery")
            } else {
                ui_kit::t!("queue.status.idle")
            }
        }
        controller::RunState::Connecting => ui_kit::t!("queue.status.connecting"),
        controller::RunState::Running => match run.current() {
            Some(kind) => ui_kit::t!("queue.status.running", ui_kit::t!(card_name_key(kind))),
            None => ui_kit::t!("queue.status.running_no_task"),
        },
        controller::RunState::Stopping => ui_kit::t!("queue.status.stopping"),
    }
}

fn run_notice_text(notice: &controller::RunNotice) -> String {
    match notice {
        controller::RunNotice::ConnectFailed(reason) => ui_kit::t!("queue.error.connect", reason),
        controller::RunNotice::InitFailed(reason) => ui_kit::t!("queue.error.init", reason),
        controller::RunNotice::RunRejected(reason) => {
            ui_kit::t!("queue.error.run_rejected", reason)
        }
        controller::RunNotice::StopRejected(reason) => {
            ui_kit::t!("queue.error.stop_rejected", reason)
        }
        controller::RunNotice::RunFailed { reasons } => {
            ui_kit::t!("queue.error.run_failed", reasons.join("; "))
        }
        controller::RunNotice::Disconnected => ui_kit::t!("queue.error.disconnected"),
        controller::RunNotice::StopTimedOut => ui_kit::t!("queue.error.stop_timeout"),
        controller::RunNotice::SessionClosed => ui_kit::t!("queue.error.session_closed"),
    }
}

fn start_error_text(error: &controller::StartError) -> String {
    match error {
        controller::StartError::RuntimeNotReady => ui_kit::t!("queue.start.runtime"),
        controller::StartError::EmptyAddress => ui_kit::t!("queue.start.address"),
        controller::StartError::EmptyQueue => ui_kit::t!("queue.start.empty"),
        controller::StartError::InvalidTask { task, reason } => {
            ui_kit::t!(
                "queue.start.invalid",
                ui_kit::t!(card_name_key(*task)),
                reason
            )
        }
        controller::StartError::Busy => ui_kit::t!("queue.start.busy"),
        controller::StartError::AwaitingRecovery => ui_kit::t!("queue.start.recovery"),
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

fn facility_label(name: &str) -> String {
    let key = match name {
        "Power" => "queue.facility.power",
        "Office" => "queue.facility.office",
        "Control" => "queue.facility.control",
        "Mfg" => "queue.facility.mfg",
        "Trade" => "queue.facility.trade",
        "Reception" => "queue.facility.reception",
        "Recycle" => "queue.facility.recycle",
        "Dorm" => "queue.facility.dorm",
        "Processing" => "queue.facility.processing",
        "Training" => "queue.facility.training",
        "AssistantChange" => "queue.facility.assistant_change",
        other => return other.to_owned(),
    };
    ui_kit::t!(key)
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

/// Parse the recruit-times field: a number is clamped to at least 1, while
/// blank or non-numeric input becomes 0 so `TaskSpec::validate` blocks the
/// start and highlights the card.
fn recruit_times_from_text(text: &str) -> i32 {
    text.trim()
        .parse::<i64>()
        .map(|value| value.clamp(1, 999) as i32)
        .unwrap_or(0)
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

    #[test]
    fn recruit_times_are_clamped_and_malformed_input_is_rejected() {
        assert_eq!(recruit_times_from_text("4"), 4);
        assert_eq!(recruit_times_from_text(" 12 "), 12);
        assert_eq!(recruit_times_from_text("0"), 1);
        assert_eq!(recruit_times_from_text("-3"), 1);
        assert_eq!(recruit_times_from_text("1000"), 999);
        assert_eq!(recruit_times_from_text(""), 0);
        assert_eq!(recruit_times_from_text("abc"), 0);
    }
}
