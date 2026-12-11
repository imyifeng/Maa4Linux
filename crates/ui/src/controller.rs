//! Pure UI logic: formatting and startup gates.
//!
//! Nothing here depends on GPUI, so it can be tested without opening a window.

use std::path::Path;
use std::time::{Duration, Instant};

use maa::{CoreEvent, EventKind, RunOutcome, TaskSpec, TaskType};
use maa4linux::config::TaskConfig;
use maa4linux::runtime::{RuntimeError, RuntimeReport};
use serde_json::Value;

/// The enabled tasks of a queue, in execution order.
///
/// Disabled cards are dropped (the core must not receive them at all) and
/// task types this client does not know are skipped and reported, so a
/// hand-edited config cannot make the plan silently wrong.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueuePlan {
    pub tasks: Vec<TaskSpec>,
    pub skipped: Vec<String>,
}

impl QueuePlan {
    pub fn from_tasks(tasks: &[TaskConfig]) -> Self {
        let mut plan = Self {
            tasks: Vec::new(),
            skipped: Vec::new(),
        };
        for task in tasks.iter().filter(|task| task.enabled) {
            match TaskType::parse(&task.task_type) {
                Some(kind) => plan.tasks.push(TaskSpec::from_params(kind, &task.params)),
                None => plan.skipped.push(task.task_type.clone()),
            }
        }
        plan
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Reject the plan before anything reaches the core.
    ///
    /// Returns the first offending card so the UI can highlight it instead of
    /// showing one opaque failure for the whole queue.
    pub fn validate(&self) -> Result<(), InvalidTask> {
        for spec in &self.tasks {
            if let Err(error) = spec.validate() {
                return Err(InvalidTask {
                    task: spec.task_type(),
                    reason: error.to_string(),
                });
            }
        }
        Ok(())
    }
}

/// One card whose parameters the core (or this client) would reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidTask {
    pub task: TaskType,
    pub reason: String,
}

/// Move the card named `from` into the slot currently held by `to`, keeping
/// every other card in order. Returns true when the order actually changed.
pub fn move_task(tasks: &mut Vec<TaskConfig>, from: &str, to: &str) -> bool {
    if from == to {
        return false;
    }
    let Some(from_index) = tasks.iter().position(|task| task.task_type == from) else {
        return false;
    };
    let Some(to_index) = tasks.iter().position(|task| task.task_type == to) else {
        return false;
    };
    let task = tasks.remove(from_index);
    let insert_at = to_index.min(tasks.len());
    tasks.insert(insert_at, task);
    true
}

/// Move the facility at `from` into the slot at `to`, keeping every other
/// facility in order. Returns true when the order actually changed.
pub fn move_facility(order: &mut Vec<String>, from: usize, to: usize) -> bool {
    if from == to || from >= order.len() || to >= order.len() {
        return false;
    }
    let facility = order.remove(from);
    order.insert(to, facility);
    true
}

/// How long a stop may stay unacknowledged before the UI reports it.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// What the run controls and the status line show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunState {
    #[default]
    Idle,
    Connecting,
    Running,
    Stopping,
}

impl RunState {
    /// Whether a run owns the session (so editing must be locked).
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// A visible reason for leaving or refusing a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunNotice {
    ConnectFailed(String),
    InitFailed(String),
    RunRejected(String),
    StopRejected(String),
    RunFailed { reasons: Vec<String> },
    Disconnected,
    StopTimedOut,
    SessionClosed,
}

/// Why a start request was refused. `InvalidTask` names the card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartError {
    RuntimeNotReady,
    EmptyAddress,
    EmptyQueue,
    InvalidTask { task: TaskType, reason: String },
    Busy,
    AwaitingRecovery,
}

/// What the shell must ask the session to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunCommand {
    Connect,
    Run(Vec<TaskSpec>),
    Stop,
}

/// Everything the start gate looks at.
#[derive(Debug, Clone)]
pub struct StartInput<'a> {
    pub runtime_ready: bool,
    pub address: &'a str,
    /// Built by the shell with [`QueuePlan::from_tasks`]; the reducer takes it
    /// by value so the plan it dispatches is exactly the plan it validated.
    pub plan: QueuePlan,
}

/// The pure run state machine: commands in, commands out, no GPUI and no core.
///
/// The shell feeds it user actions, `SessionEvent`s and the current time; the
/// tests feed it the same things directly.
#[derive(Debug, Default)]
pub struct RunReducer {
    state: RunState,
    plan: Vec<TaskSpec>,
    task_ids: Vec<i32>,
    current: Option<TaskType>,
    /// A task-chain start seen before `AsstStart` was acknowledged.
    pending_task_id: Option<i32>,
    notice: Option<RunNotice>,
    needs_recovery: bool,
    stop_deadline: Option<Instant>,
    timed_out: bool,
}

impl RunReducer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> RunState {
        self.state
    }

    /// The task the core is on, mapped from a task-chain callback.
    pub fn current(&self) -> Option<TaskType> {
        self.current
    }

    pub fn notice(&self) -> Option<&RunNotice> {
        self.notice.as_ref()
    }

    /// True after a stop timed out and before a terminal event or a rebuild.
    pub fn needs_recovery(&self) -> bool {
        self.needs_recovery
    }

    /// Switches, drag, parameter inputs and the start button are locked while
    /// a run owns the session, and while a timed-out stop awaits recovery.
    pub fn is_locked(&self) -> bool {
        self.state.is_active() || self.needs_recovery
    }

    /// Validate everything, then move to `Connecting`.
    pub fn start(&mut self, input: StartInput<'_>) -> Result<RunCommand, StartError> {
        if self.needs_recovery {
            return Err(StartError::AwaitingRecovery);
        }
        if self.state.is_active() {
            return Err(StartError::Busy);
        }
        if !input.runtime_ready {
            return Err(StartError::RuntimeNotReady);
        }
        if input.address.trim().is_empty() {
            return Err(StartError::EmptyAddress);
        }

        let plan = input.plan;
        if plan.is_empty() {
            return Err(StartError::EmptyQueue);
        }
        if let Err(invalid) = plan.validate() {
            return Err(StartError::InvalidTask {
                task: invalid.task,
                reason: invalid.reason,
            });
        }

        self.plan = plan.tasks;
        self.task_ids.clear();
        self.current = None;
        self.notice = None;
        self.stop_deadline = None;
        self.timed_out = false;
        self.state = RunState::Connecting;
        Ok(RunCommand::Connect)
    }

    /// The core reported `Connected`: append the plan in queue order.
    pub fn connected(&mut self) -> Option<RunCommand> {
        if self.state != RunState::Connecting {
            return None;
        }
        Some(RunCommand::Run(self.plan.clone()))
    }

    pub fn connect_failed(&mut self, reason: impl Into<String>) {
        if self.state == RunState::Idle {
            return;
        }
        self.reset_to_idle();
        self.notice = Some(RunNotice::ConnectFailed(reason.into()));
    }

    pub fn init_failed(&mut self, reason: impl Into<String>) {
        if self.state == RunState::Idle && self.notice.is_some() {
            return;
        }
        self.reset_to_idle();
        self.notice = Some(RunNotice::InitFailed(reason.into()));
    }

    /// The actor acknowledged `AsstStart`; the chain is running now.
    pub fn run_started(&mut self, task_ids: Vec<i32>) {
        if self.state != RunState::Connecting {
            return;
        }
        self.task_ids = task_ids;
        let pending = self.pending_task_id.take();
        self.current = self.resolve_task(pending);
        self.state = RunState::Running;
    }

    pub fn run_rejected(&mut self, reason: impl Into<String>) {
        self.reset_to_idle();
        self.notice = Some(RunNotice::RunRejected(reason.into()));
    }

    pub fn stop_rejected(&mut self, reason: impl Into<String>) {
        if self.state == RunState::Stopping {
            self.state = if self.task_ids.is_empty() {
                RunState::Connecting
            } else {
                RunState::Running
            };
        }
        self.stop_deadline = None;
        self.notice = Some(RunNotice::StopRejected(reason.into()));
    }

    /// Ask the core to stop, starting the 30-second budget.
    pub fn request_stop(&mut self, now: Instant) -> Option<RunCommand> {
        if !matches!(self.state, RunState::Connecting | RunState::Running) {
            return None;
        }
        self.state = RunState::Stopping;
        self.stop_deadline = Some(now + STOP_TIMEOUT);
        self.timed_out = false;
        Some(RunCommand::Stop)
    }

    /// Report a stop that outlived its budget, exactly once.
    ///
    /// The run is forced back to `Idle` with a visible reason, but the start
    /// gate stays shut until the terminal event arrives or the shell rebuilds
    /// the session.
    pub fn poll_stop_timeout(&mut self, now: Instant) -> Option<RunNotice> {
        if self.state != RunState::Stopping || self.timed_out {
            return None;
        }
        if self.stop_deadline.is_some_and(|deadline| now < deadline) {
            return None;
        }
        self.timed_out = true;
        self.state = RunState::Idle;
        self.stop_deadline = None;
        self.current = None;
        self.needs_recovery = true;
        self.notice = Some(RunNotice::StopTimedOut);
        Some(RunNotice::StopTimedOut)
    }

    /// The task chain reached a terminal state.
    pub fn outcome(&mut self, outcome: RunOutcome) {
        let notice = match outcome {
            RunOutcome::Completed { .. } | RunOutcome::Stopped { .. } => None,
            RunOutcome::Failed { reasons, .. } => Some(RunNotice::RunFailed { reasons }),
            RunOutcome::Disconnected { .. } => Some(RunNotice::Disconnected),
        };
        self.reset_to_idle();
        self.notice = notice;
    }

    /// The actor thread ended. A stop the user asked for is not an error.
    pub fn session_closed(&mut self) {
        let expected = self.state == RunState::Stopping;
        self.reset_to_idle();
        if !expected && self.notice.is_none() {
            self.notice = Some(RunNotice::SessionClosed);
        }
    }

    /// The shell rebuilt the session after a timed-out stop.
    pub fn recover(&mut self) {
        self.needs_recovery = false;
        self.timed_out = false;
    }

    /// Track the current task from the task-chain callbacks.
    ///
    /// `taskid` lives at the top level of MaaCore's payload; `details` is
    /// checked too so a core that nests it still works.
    pub fn core_event(&mut self, event: &CoreEvent) {
        if event.kind == EventKind::AllTasksCompleted {
            self.current = None;
            return;
        }
        let Some(task_id) = event_task_id(event) else {
            return;
        };
        if self.state != RunState::Running {
            // A fast core can report the first chain before the run
            // acknowledgement reaches the UI thread; keep it until the ids
            // are known.
            if event.msg_id == TASK_CHAIN_START {
                self.pending_task_id = Some(task_id);
            }
            return;
        }
        let Some(index) = self.task_ids.iter().position(|id| *id == task_id) else {
            return;
        };
        match event.msg_id {
            TASK_CHAIN_START => {
                self.current = self.plan.get(index).map(TaskSpec::task_type);
            }
            TASK_CHAIN_COMPLETED
                if self.current == self.plan.get(index).map(TaskSpec::task_type) =>
            {
                self.current = None;
            }
            _ => {}
        }
    }

    fn resolve_task(&self, task_id: Option<i32>) -> Option<TaskType> {
        let task_id = task_id?;
        let index = self.task_ids.iter().position(|id| *id == task_id)?;
        self.plan.get(index).map(TaskSpec::task_type)
    }

    fn reset_to_idle(&mut self) {
        self.state = RunState::Idle;
        self.plan.clear();
        self.task_ids.clear();
        self.current = None;
        self.pending_task_id = None;
        self.notice = None;
        self.stop_deadline = None;
        self.timed_out = false;
        self.needs_recovery = false;
    }
}

const TASK_CHAIN_START: i32 = 10001;
const TASK_CHAIN_COMPLETED: i32 = 10002;

fn event_task_id(event: &CoreEvent) -> Option<i32> {
    let id = event
        .details
        .get("taskid")
        .and_then(Value::as_i64)
        .or_else(|| event.json().get("taskid").and_then(Value::as_i64))?;
    i32::try_from(id).ok()
}

/// Human-readable duration for the connection-test line.
///
/// Sub-second values stay in milliseconds; longer values use seconds with
/// enough precision to see slow ADB handshakes without a wall of digits.
pub fn format_elapsed(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < 1_000 {
        format!("{millis} ms")
    } else if elapsed.as_secs() < 10 {
        format!("{:.2} s", elapsed.as_secs_f64())
    } else {
        format!("{:.1} s", elapsed.as_secs_f64())
    }
}

/// `1280×720`, or `None` when the core did not report a resolution.
pub fn resolution_text(resolution: Option<(u32, u32)>) -> Option<String> {
    resolution.map(|(width, height)| format!("{width}×{height}"))
}

/// What the blocking startup page should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeGate {
    Ready {
        version: String,
    },
    Blocked {
        path: String,
        reason: String,
        next_step: String,
    },
}

/// Turn a runtime inspection into either the main UI or the blocking page.
pub fn runtime_gate(
    runtime_root: &Path,
    result: Result<RuntimeReport, RuntimeError>,
) -> RuntimeGate {
    match result {
        Ok(report) => RuntimeGate::Ready {
            version: report.core_version,
        },
        Err(error) => RuntimeGate::Blocked {
            path: runtime_root.display().to_string(),
            reason: error.to_string(),
            next_step: error.next_step().to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn elapsed_uses_milliseconds_below_one_second() {
        assert_eq!(format_elapsed(Duration::ZERO), "0 ms");
        assert_eq!(format_elapsed(Duration::from_millis(850)), "850 ms");
        assert_eq!(format_elapsed(Duration::from_millis(999)), "999 ms");
    }

    #[test]
    fn elapsed_uses_seconds_from_one_second() {
        assert_eq!(format_elapsed(Duration::from_millis(1_234)), "1.23 s");
        assert_eq!(format_elapsed(Duration::from_millis(9_876)), "9.88 s");
        assert_eq!(format_elapsed(Duration::from_secs(12)), "12.0 s");
    }

    #[test]
    fn resolution_is_formatted_with_a_multiplication_sign() {
        assert_eq!(
            resolution_text(Some((1280, 720))).as_deref(),
            Some("1280×720")
        );
        assert_eq!(resolution_text(None), None);
    }

    #[test]
    fn an_untouched_queue_plans_all_six_cards_in_order() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();

        let plan = QueuePlan::from_tasks(&config.tasks);
        let kinds: Vec<TaskType> = plan.tasks.iter().map(TaskSpec::task_type).collect();
        assert_eq!(
            kinds,
            [
                TaskType::StartUp,
                TaskType::Fight,
                TaskType::Infrast,
                TaskType::Recruit,
                TaskType::Mall,
                TaskType::Award,
            ]
        );
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn disabled_cards_do_not_enter_the_plan() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();
        config.tasks[0].enabled = false;
        config.tasks[4].enabled = false;

        let plan = QueuePlan::from_tasks(&config.tasks);
        let kinds: Vec<TaskType> = plan.tasks.iter().map(TaskSpec::task_type).collect();
        assert_eq!(
            kinds,
            [
                TaskType::Fight,
                TaskType::Infrast,
                TaskType::Recruit,
                TaskType::Award,
            ]
        );
    }

    #[test]
    fn reordering_the_config_reorders_the_plan() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();
        config.tasks.swap(0, 3);

        let plan = QueuePlan::from_tasks(&config.tasks);
        assert_eq!(plan.tasks[0].task_type(), TaskType::Recruit);
        assert_eq!(plan.tasks[3].task_type(), TaskType::StartUp);
    }

    #[test]
    fn unknown_task_types_are_skipped_without_breaking_the_plan() {
        let tasks = vec![
            TaskConfig {
                task_type: "Roguelike".to_owned(),
                enabled: true,
                params: serde_json::json!({}),
                extra: Default::default(),
            },
            TaskConfig {
                task_type: "Fight".to_owned(),
                enabled: true,
                params: serde_json::json!({"stage": "1-7", "times": 2}),
                extra: Default::default(),
            },
        ];

        let plan = QueuePlan::from_tasks(&tasks);
        assert_eq!(plan.tasks.len(), 1);
        assert_eq!(plan.tasks[0].task_type(), TaskType::Fight);
        assert_eq!(plan.skipped, vec!["Roguelike"]);
    }

    #[test]
    fn typed_params_survive_the_config_round_trip() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();

        let fight = TaskSpec::from_params(TaskType::Fight, &config.tasks[1].params);
        let TaskSpec::Fight(params) = fight else {
            panic!("expected Fight");
        };
        assert_eq!(params.stage, "");
        assert_eq!(params.times, None);
        assert_eq!(params.series, Some(0));

        config.tasks[1].params = serde_json::json!({
            "stage": "CE-6",
            "times": 3,
            "medicine": 2,
            "stone": 1,
            "series": -1,
        });
        let text = config.to_json();
        let reparsed = maa4linux::config::Config::parse(&text).expect("round-trip");
        assert_eq!(reparsed.tasks[1].params, config.tasks[1].params);

        let plan = QueuePlan::from_tasks(&reparsed.tasks);
        assert_eq!(
            plan.tasks[1].params_json(),
            serde_json::json!({
                "stage": "CE-6",
                "times": 3,
                "medicine": 2,
                "stone": 1,
                "series": -1,
            })
        );
    }

    #[test]
    fn an_empty_plan_reports_itself_empty() {
        assert!(QueuePlan::from_tasks(&[]).is_empty());
    }

    #[test]
    fn a_complete_runtime_opens_the_main_ui() {
        let root = PathBuf::from("/opt/maa");
        let gate = runtime_gate(
            &root,
            Ok(RuntimeReport {
                runtime_root: root.clone(),
                lib_path: root.join("lib").join("libMaaCore.so"),
                core_version: "v6.23.3".to_owned(),
                installed_at: None,
            }),
        );
        assert_eq!(
            gate,
            RuntimeGate::Ready {
                version: "v6.23.3".to_owned()
            }
        );
    }

    #[test]
    fn a_missing_runtime_blocks_with_path_and_next_step() {
        let root = PathBuf::from("/opt/maa");
        let gate = runtime_gate(&root, Err(RuntimeError::MissingRoot { root: root.clone() }));
        let RuntimeGate::Blocked {
            path,
            reason,
            next_step,
        } = gate
        else {
            panic!("a missing runtime must block");
        };
        assert_eq!(path, "/opt/maa");
        assert!(reason.contains("does not exist"), "{reason}");
        assert!(next_step.contains("runtime install"), "{next_step}");
    }

    fn task_types(tasks: &[TaskConfig]) -> Vec<&str> {
        tasks.iter().map(|task| task.task_type.as_str()).collect()
    }

    #[test]
    fn moving_the_last_card_to_the_front_reorders_the_queue() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();

        assert!(move_task(
            &mut config.tasks,
            TaskType::Award.as_str(),
            TaskType::StartUp.as_str()
        ));
        assert_eq!(
            task_types(&config.tasks),
            [
                TaskType::Award.as_str(),
                TaskType::StartUp.as_str(),
                TaskType::Fight.as_str(),
                TaskType::Infrast.as_str(),
                TaskType::Recruit.as_str(),
                TaskType::Mall.as_str(),
            ]
        );
    }

    #[test]
    fn moving_a_card_forward_takes_the_target_slot() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();

        assert!(move_task(
            &mut config.tasks,
            TaskType::StartUp.as_str(),
            TaskType::Infrast.as_str()
        ));
        assert_eq!(
            task_types(&config.tasks),
            [
                TaskType::Fight.as_str(),
                TaskType::Infrast.as_str(),
                TaskType::StartUp.as_str(),
                TaskType::Recruit.as_str(),
                TaskType::Mall.as_str(),
                TaskType::Award.as_str(),
            ]
        );
    }

    #[test]
    fn moving_a_facility_reorders_the_list_in_place() {
        let mut order: Vec<String> = ["Power", "Office", "Control", "Trade"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        assert!(move_facility(&mut order, 3, 0));
        assert_eq!(order, ["Trade", "Power", "Office", "Control"]);

        assert!(move_facility(&mut order, 0, 2));
        assert_eq!(order, ["Power", "Office", "Trade", "Control"]);

        assert!(!move_facility(&mut order, 1, 1));
        assert!(!move_facility(&mut order, 9, 0));
        assert!(!move_facility(&mut order, 0, 9));
        assert_eq!(order, ["Power", "Office", "Trade", "Control"]);
    }

    #[test]
    fn moving_a_card_onto_itself_or_an_unknown_card_does_nothing() {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();
        let before = task_types(&config.tasks).join(",");

        assert!(!move_task(
            &mut config.tasks,
            TaskType::Fight.as_str(),
            TaskType::Fight.as_str()
        ));
        assert!(!move_task(
            &mut config.tasks,
            "Roguelike",
            TaskType::Fight.as_str()
        ));
        assert_eq!(task_types(&config.tasks).join(","), before);
    }

    fn queue() -> Vec<TaskConfig> {
        let mut config = maa4linux::config::Config::default();
        config.ensure_default_queue();
        config.tasks
    }

    fn start_input(tasks: &[TaskConfig]) -> StartInput<'static> {
        StartInput {
            runtime_ready: true,
            address: "emulator-5554",
            plan: QueuePlan::from_tasks(tasks),
        }
    }

    fn spec_kinds(tasks: &[TaskSpec]) -> Vec<TaskType> {
        tasks.iter().map(TaskSpec::task_type).collect()
    }

    fn chain_event(msg_id: i32, task_id: i32) -> CoreEvent {
        CoreEvent::from_message(
            msg_id,
            &format!(r#"{{"taskchain":"Fight","taskid":{task_id}}}"#),
        )
    }

    #[test]
    fn start_requires_a_ready_runtime() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let input = StartInput {
            runtime_ready: false,
            ..start_input(&tasks)
        };

        assert_eq!(run.start(input), Err(StartError::RuntimeNotReady));
        assert_eq!(run.state(), RunState::Idle);
    }

    #[test]
    fn start_requires_a_device_address() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let input = StartInput {
            address: "   ",
            ..start_input(&tasks)
        };

        assert_eq!(run.start(input), Err(StartError::EmptyAddress));
        assert_eq!(run.state(), RunState::Idle);
    }

    #[test]
    fn start_requires_at_least_one_enabled_card() {
        let mut tasks = queue();
        for task in &mut tasks {
            task.enabled = false;
        }
        let mut run = RunReducer::new();

        assert_eq!(run.start(start_input(&tasks)), Err(StartError::EmptyQueue));
        assert_eq!(run.state(), RunState::Idle);
    }

    #[test]
    fn start_names_the_invalid_card() {
        let tasks = queue();
        let mut plan = QueuePlan::from_tasks(&tasks);
        plan.tasks[1] = TaskSpec::Fight(maa::FightParams {
            times: Some(0),
            ..maa::FightParams::default_for_queue()
        });
        let mut run = RunReducer::new();

        let error = run
            .start(StartInput {
                plan,
                ..start_input(&tasks)
            })
            .expect_err("zero times on an enabled card must block the start");
        let StartError::InvalidTask { task, reason } = error else {
            panic!("expected the offending card, got {error:?}");
        };
        assert_eq!(task, TaskType::Fight);
        assert!(reason.contains("times"), "{reason}");
        assert_eq!(run.state(), RunState::Idle);
    }

    #[test]
    fn a_successful_run_follows_connect_append_and_completion() {
        let tasks = queue();
        let mut run = RunReducer::new();

        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));
        assert_eq!(run.state(), RunState::Connecting);
        assert!(run.is_locked(), "editing must be locked while connecting");

        let Some(RunCommand::Run(plan)) = run.connected() else {
            panic!("a connected core must append the plan");
        };
        assert_eq!(
            spec_kinds(&plan),
            [
                TaskType::StartUp,
                TaskType::Fight,
                TaskType::Infrast,
                TaskType::Recruit,
                TaskType::Mall,
                TaskType::Award,
            ]
        );

        run.run_started(vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(run.state(), RunState::Running);
        assert!(run.current().is_none());

        run.core_event(&chain_event(10001, 3));
        assert_eq!(run.current(), Some(TaskType::Infrast));
        run.core_event(&chain_event(10002, 3));
        assert_eq!(run.current(), None);

        run.outcome(RunOutcome::Completed {
            task_ids: vec![1, 2, 3, 4, 5, 6],
        });
        assert_eq!(run.state(), RunState::Idle);
        assert!(!run.is_locked());
        assert_eq!(run.notice(), None);
    }

    #[test]
    fn disabled_cards_never_reach_the_run_command() {
        let mut tasks = queue();
        tasks[0].enabled = false;
        tasks[4].enabled = false;
        let mut run = RunReducer::new();

        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));
        let Some(RunCommand::Run(plan)) = run.connected() else {
            panic!("expected the plan");
        };
        assert_eq!(
            spec_kinds(&plan),
            [
                TaskType::Fight,
                TaskType::Infrast,
                TaskType::Recruit,
                TaskType::Award,
            ]
        );
    }

    #[test]
    fn a_reordered_queue_keeps_its_order_in_the_run_command() {
        let mut tasks = queue();
        tasks.swap(0, 3);
        let mut run = RunReducer::new();

        run.start(start_input(&tasks)).expect("start");
        let Some(RunCommand::Run(plan)) = run.connected() else {
            panic!("expected the plan");
        };
        assert_eq!(plan[0].task_type(), TaskType::Recruit);
        assert_eq!(plan[3].task_type(), TaskType::StartUp);
    }

    #[test]
    fn a_failed_connection_returns_to_idle_with_the_reason() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");

        run.connect_failed("device emulator-5554 was not found by adb");

        assert_eq!(run.state(), RunState::Idle);
        assert!(!run.is_locked());
        assert_eq!(
            run.notice(),
            Some(&RunNotice::ConnectFailed(
                "device emulator-5554 was not found by adb".to_owned()
            ))
        );
        // The same gate must accept a fresh attempt.
        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));
        assert_eq!(run.notice(), None);
    }

    #[test]
    fn a_failed_run_reports_the_core_reasons() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1, 2]);

        run.outcome(RunOutcome::Failed {
            task_ids: vec![1, 2],
            reasons: vec!["Fight: stage not found".to_owned()],
        });

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(
            run.notice(),
            Some(&RunNotice::RunFailed {
                reasons: vec!["Fight: stage not found".to_owned()],
            })
        );
    }

    #[test]
    fn a_lost_device_returns_to_idle_with_a_disconnect_reason() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);

        run.outcome(RunOutcome::Disconnected { task_ids: vec![1] });

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(run.notice(), Some(&RunNotice::Disconnected));
    }

    #[test]
    fn start_is_refused_while_a_run_owns_the_session() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let now = Instant::now();

        run.start(start_input(&tasks)).expect("start");
        assert_eq!(
            run.start(start_input(&tasks)),
            Err(StartError::Busy),
            "Connecting"
        );

        run.connected();
        run.run_started(vec![1]);
        assert_eq!(
            run.start(start_input(&tasks)),
            Err(StartError::Busy),
            "Running"
        );

        assert_eq!(run.request_stop(now), Some(RunCommand::Stop));
        assert_eq!(
            run.start(start_input(&tasks)),
            Err(StartError::Busy),
            "Stopping"
        );
    }

    #[test]
    fn a_confirmed_stop_returns_to_idle_without_a_complaint() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1, 2]);

        assert_eq!(run.request_stop(Instant::now()), Some(RunCommand::Stop));
        assert_eq!(run.state(), RunState::Stopping);
        assert!(run.is_locked(), "editing must be locked while stopping");

        run.outcome(RunOutcome::Stopped {
            task_ids: vec![1, 2],
        });
        assert_eq!(run.state(), RunState::Idle);
        assert!(!run.is_locked());
        assert_eq!(run.notice(), None);
    }

    #[test]
    fn stopping_twice_or_from_idle_does_nothing() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let now = Instant::now();
        assert_eq!(run.request_stop(now), None);

        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);
        assert_eq!(run.request_stop(now), Some(RunCommand::Stop));
        assert_eq!(run.request_stop(now), None);
    }

    #[test]
    fn a_stop_that_outlives_thirty_seconds_is_visible_and_blocks_starting() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let now = Instant::now();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);
        run.request_stop(now);

        assert_eq!(
            run.poll_stop_timeout(now + Duration::from_secs(29)),
            None,
            "29 seconds is still inside the budget"
        );
        assert_eq!(
            run.poll_stop_timeout(now + Duration::from_secs(30)),
            Some(RunNotice::StopTimedOut)
        );

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(run.notice(), Some(&RunNotice::StopTimedOut));
        assert!(run.needs_recovery());
        assert!(run.is_locked(), "a stuck stop must keep editing locked");
        assert_eq!(
            run.start(start_input(&tasks)),
            Err(StartError::AwaitingRecovery)
        );
        assert_eq!(run.poll_stop_timeout(now + Duration::from_secs(60)), None);
    }

    #[test]
    fn a_late_terminal_event_after_a_timeout_reopens_the_start_gate() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let now = Instant::now();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);
        run.request_stop(now);
        run.poll_stop_timeout(now + STOP_TIMEOUT);

        run.outcome(RunOutcome::Stopped { task_ids: vec![1] });

        assert!(!run.needs_recovery());
        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));
    }

    #[test]
    fn an_explicit_session_rebuild_after_a_timeout_reopens_the_start_gate() {
        let tasks = queue();
        let mut run = RunReducer::new();
        let now = Instant::now();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);
        run.request_stop(now);
        run.poll_stop_timeout(now + STOP_TIMEOUT);

        run.recover();

        assert!(!run.needs_recovery());
        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));
    }

    #[test]
    fn an_init_failure_is_reported_and_leaves_the_run_idle() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");

        run.init_failed("cannot load libMaaCore.so");

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(
            run.notice(),
            Some(&RunNotice::InitFailed(
                "cannot load libMaaCore.so".to_owned()
            ))
        );
    }

    #[test]
    fn a_rejected_append_or_stop_returns_to_the_previous_state_with_the_reason() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();

        run.run_rejected("MaaCore rejected AsstStart");
        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(
            run.notice(),
            Some(&RunNotice::RunRejected(
                "MaaCore rejected AsstStart".to_owned()
            ))
        );

        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);
        run.request_stop(Instant::now());
        run.stop_rejected("AsstStop returned 0");
        assert_eq!(run.state(), RunState::Running);
        assert_eq!(
            run.notice(),
            Some(&RunNotice::StopRejected("AsstStop returned 0".to_owned()))
        );
    }

    #[test]
    fn a_closed_session_is_reported_when_the_user_did_not_ask_for_it() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1]);

        run.session_closed();

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(run.notice(), Some(&RunNotice::SessionClosed));
    }

    #[test]
    fn a_task_chain_event_for_an_unknown_id_is_ignored() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();
        run.run_started(vec![1, 2]);

        run.core_event(&chain_event(10001, 99));

        assert_eq!(run.current(), None);
    }

    #[test]
    fn a_task_chain_start_seen_before_the_run_ack_is_kept() {
        let tasks = queue();
        let mut run = RunReducer::new();
        run.start(start_input(&tasks)).expect("start");
        run.connected();

        run.core_event(&chain_event(10001, 2));

        run.run_started(vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(run.current(), Some(TaskType::Fight));
    }

    // --- fake core: the reducer's commands reach `AsstAppendTask`/`AsstStop` ---

    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use maa::{ConnectRequest, CoreApi, CoreFactory, Session, SessionEvent, TouchMode};

    #[derive(Default)]
    struct FakeShared {
        appended: Vec<TaskType>,
        stops: usize,
    }

    struct FakeCore {
        shared: Arc<Mutex<FakeShared>>,
        connected: bool,
        started: bool,
        next_id: i32,
        events: VecDeque<CoreEvent>,
    }

    impl CoreApi for FakeCore {
        fn version(&self) -> String {
            "fake".to_owned()
        }

        fn set_touch_mode(&mut self, _mode: TouchMode) -> Result<(), String> {
            Ok(())
        }

        fn async_connect(&mut self, _request: &ConnectRequest) -> Result<i32, String> {
            self.connected = true;
            Ok(1)
        }

        fn connected(&mut self) -> bool {
            self.connected
        }

        fn append_task(&mut self, task: &TaskSpec) -> Result<i32, String> {
            self.shared
                .lock()
                .expect("fake lock")
                .appended
                .push(task.task_type());
            self.next_id += 1;
            Ok(self.next_id)
        }

        fn start(&mut self) -> Result<(), String> {
            self.started = true;
            Ok(())
        }

        fn stop(&mut self) -> Result<(), String> {
            self.shared.lock().expect("fake lock").stops += 1;
            if self.started {
                self.started = false;
                self.events.push_back(CoreEvent::from_message(
                    10004,
                    r#"{"taskchain":"Fight","taskid":1}"#,
                ));
            }
            Ok(())
        }

        fn take_events(&mut self) -> Vec<CoreEvent> {
            self.events.drain(..).collect()
        }

        fn take_image(&mut self) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }
    }

    struct FakeFactory {
        shared: Arc<Mutex<FakeShared>>,
    }

    impl CoreFactory for FakeFactory {
        fn open(self: Box<Self>) -> Result<Box<dyn CoreApi>, String> {
            Ok(Box::new(FakeCore {
                shared: self.shared,
                connected: false,
                started: false,
                next_id: 0,
                events: VecDeque::new(),
            }))
        }
    }

    fn wait_for(
        session: &Session,
        what: &str,
        mut predicate: impl FnMut(&SessionEvent) -> bool,
    ) -> SessionEvent {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match session.events().recv_timeout(Duration::from_millis(50)) {
                Ok(event) => {
                    if predicate(&event) {
                        return event;
                    }
                }
                Err(error) if Instant::now() >= deadline => {
                    panic!("timed out waiting for {what}: {error:?}")
                }
                Err(_) => {}
            }
        }
    }

    #[test]
    fn the_reducer_dispatches_the_plan_in_order_and_the_stop_reaches_the_core() {
        let shared = Arc::new(Mutex::new(FakeShared::default()));
        let mut session = Session::spawn(Box::new(FakeFactory {
            shared: Arc::clone(&shared),
        }));
        wait_for(&session, "Ready", |event| {
            matches!(event, SessionEvent::Ready { .. })
        });

        let tasks = queue();
        let mut run = RunReducer::new();
        assert_eq!(run.start(start_input(&tasks)), Ok(RunCommand::Connect));

        let ack = session
            .connect(
                ConnectRequest::new("adb", "emulator-5554", "General", TouchMode::Maatouch),
                Duration::from_secs(5),
            )
            .expect("actor accepts connect");
        ack.recv_timeout(Duration::from_secs(5))
            .expect("connect ack")
            .expect("connect accepted");
        wait_for(&session, "Connected", |event| {
            matches!(
                event,
                SessionEvent::State(maa::ConnectState::Connected { .. })
            )
        });

        let Some(RunCommand::Run(plan)) = run.connected() else {
            panic!("a connected core must append the plan");
        };
        let expected = spec_kinds(&plan);
        let ack = session.run(plan).expect("actor accepts run");
        let started = ack
            .recv_timeout(Duration::from_secs(5))
            .expect("run ack")
            .expect("run accepted");
        assert_eq!(started.task_ids.len(), expected.len());
        run.run_started(started.task_ids);
        assert_eq!(run.state(), RunState::Running);
        assert_eq!(
            *shared.lock().expect("fake lock").appended,
            expected,
            "append order must match the queue"
        );

        assert_eq!(run.request_stop(Instant::now()), Some(RunCommand::Stop));
        let ack = session.stop().expect("actor accepts stop");
        ack.recv_timeout(Duration::from_secs(5))
            .expect("stop ack")
            .expect("stop accepted");
        let outcome = wait_for(&session, "Run outcome", |event| {
            matches!(event, SessionEvent::Run(_))
        });
        let SessionEvent::Run(outcome) = outcome else {
            unreachable!()
        };
        assert!(matches!(outcome, RunOutcome::Stopped { .. }), "{outcome:?}");
        run.outcome(outcome);

        assert_eq!(run.state(), RunState::Idle);
        assert_eq!(shared.lock().expect("fake lock").stops, 1);
        session.shutdown();
    }
}
