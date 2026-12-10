//! `maa4linux run`: connect, append a task chain, follow it to a terminal
//! state, and translate that state into an exit code.
//!
//! Exit codes owned by this module:
//!
//! - `0`  all tasks completed
//! - `6`  at least one task chain failed
//! - `130` the user interrupted the run with Ctrl-C

use std::path::PathBuf;
use std::time::{Duration, Instant};

use maa::{ConnectFailure, ConnectState, RunOutcome, Session, SessionEvent, TaskError};
use serde_json::json;

use crate::AppError;
use crate::cli::RunArgs;
use crate::config::Config;
use crate::events::EventPrinter;
use crate::launch::{self, Started};
use crate::paths::{Env, RuntimeLayout};
use crate::signals;
use crate::state;

/// How often the loop wakes up to notice SIGINT and stop deadlines.
const TICK: Duration = Duration::from_millis(100);

/// How long the actor gets to acknowledge `AsstStop`.
const STOP_REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the core gets to emit a terminal task-chain event after
/// `AsstStop`. WPF uses one minute; half of that keeps Ctrl-C responsive.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Removes `<data>/run.pid` on every normal exit path.
struct RunPidGuard {
    data_root: PathBuf,
}

impl Drop for RunPidGuard {
    fn drop(&mut self) {
        state::clear_run_state(&self.data_root);
    }
}

pub fn run(args: RunArgs) -> Result<u8, AppError> {
    // Validate before resolving paths or loading the core: an invalid spec
    // must never touch MaaCore (not even dlopen).
    for task in &args.tasks {
        task.validate().map_err(|error| AppError::InvalidTask {
            reason: error.to_string(),
        })?;
    }

    // Handle Ctrl-C and `maa4linux stop` (SIGTERM) from this point on, so an
    // interrupt during connect still shuts the actor down in order.
    signals::install();

    let env = Env::from_process();
    let config_path = env.config_path()?;
    let config = Config::load(&config_path).map_err(|source| AppError::Config {
        path: config_path.clone(),
        source,
    })?;
    let layout = RuntimeLayout::resolve(&config, &env)?;
    let (request, timeout) = launch::Overrides::from(&args).resolve(&config.connection);

    // Publish the pid before connecting so `maa4linux stop` also reaches a
    // `run` that is still waiting for the device.
    let run_state = state::RunState::current(request.address.clone());
    if let Some(run_state) = run_state {
        state::write_run_state(&layout.data_root, &run_state).map_err(|source| {
            AppError::State {
                path: state::run_state_path(&layout.data_root),
                source,
            }
        })?;
    }
    let _run_pid = RunPidGuard {
        data_root: layout.data_root.clone(),
    };

    let as_json = args.json;
    let printer = EventPrinter::new(as_json);
    let Started { mut session, .. } =
        launch::start(&config, &layout, &request, timeout, None, as_json)?;

    let reply = session.run(args.tasks).map_err(|_| AppError::TaskFailed {
        detail: "the core actor stopped before the tasks started".to_owned(),
    })?;
    let started = loop {
        match reply.recv_timeout(TICK) {
            Ok(started) => break started,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                session.shutdown();
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::TaskFailed {
                    detail: "the core actor stopped before acknowledging the tasks".to_owned(),
                });
            }
        }
    };
    let started = match started {
        Ok(started) => started,
        Err(error) => return Err(map_task_error(error)),
    };
    launch::status(as_json, format!("tasks:      {:?}", started.task_ids));

    follow_run(&mut session, &printer, as_json)
}

fn follow_run(
    session: &mut Session,
    printer: &EventPrinter,
    as_json: bool,
) -> Result<u8, AppError> {
    let mut interrupted = false;
    let mut stop_deadline: Option<Instant> = None;

    loop {
        let signals_seen = signals::count();

        if signals_seen > 0 && !interrupted {
            interrupted = true;
            launch::status(as_json, "收到停止请求（Ctrl-C 或 SIGTERM），正在停止任务…");
            match session.stop() {
                Ok(reply) => match reply.recv_timeout(STOP_REPLY_TIMEOUT) {
                    Ok(Ok(())) => launch::status(as_json, "AsstStop 已接受，等待终态…"),
                    Ok(Err(error)) => launch::status(as_json, format!("停止请求失败: {error}")),
                    Err(_) => launch::status(as_json, "核心未在 5s 内确认 AsstStop"),
                },
                Err(_) => launch::status(as_json, "核心会话已关闭，无法发送 AsstStop"),
            }
            stop_deadline = Some(Instant::now() + STOP_TIMEOUT);
        } else if interrupted && signals_seen > 1 {
            launch::status(as_json, "再次收到 Ctrl-C，强制退出");
            session.abort();
            return Ok(130);
        }

        if let Some(deadline) = stop_deadline
            && Instant::now() >= deadline
        {
            launch::status(
                as_json,
                format!(
                    "核心未在 {}s 内停止，强制退出（任务可能仍在设备上运行）",
                    STOP_TIMEOUT.as_secs()
                ),
            );
            session.abort();
            return Ok(130);
        }

        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::Core(event)) => {
                printer.print(&event).map_err(AppError::Events)?;
            }
            Ok(SessionEvent::State(ConnectState::Failed { reason }))
                if matches!(reason, ConnectFailure::DeviceLost { .. }) =>
            {
                // The actor already sent `AsstStop`; this is a connection
                // failure (exit 5), not a task-chain failure.
                session.shutdown();
                return Err(AppError::Connect(reason));
            }
            Ok(SessionEvent::Run(outcome)) => {
                let code = report(&outcome, interrupted, as_json);
                session.shutdown();
                return Ok(code);
            }
            Ok(SessionEvent::Closed) | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::TaskFailed {
                    detail: "核心会话已关闭，未收到任务终态".to_owned(),
                });
            }
            Ok(_) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Print the terminal state and choose the process exit code.
fn report(outcome: &RunOutcome, interrupted: bool, as_json: bool) -> u8 {
    match outcome {
        RunOutcome::Completed { task_ids } => {
            if as_json {
                println!(
                    "{}",
                    json!({
                        "kind": "RunResult",
                        "result": "Completed",
                        "task_ids": task_ids,
                    })
                );
            } else {
                println!(
                    "AllTasksCompleted: 全部任务已完成（task ids: {}）",
                    ids(task_ids)
                );
            }
            0
        }
        RunOutcome::Failed { task_ids, reasons } => {
            let reasons = if reasons.is_empty() {
                vec!["任务链失败（核心未给出原因）".to_owned()]
            } else {
                reasons.clone()
            };

            if as_json {
                println!(
                    "{}",
                    json!({
                        "kind": "RunResult",
                        "result": "Failed",
                        "task_ids": task_ids,
                        "reasons": reasons,
                    })
                );
            } else {
                println!(
                    "任务失败: {}（task ids: {}）",
                    reasons.join("; "),
                    ids(task_ids)
                );
            }

            if interrupted { 130 } else { 6 }
        }
        RunOutcome::Stopped { task_ids } => {
            if as_json {
                println!(
                    "{}",
                    json!({
                        "kind": "RunResult",
                        "result": "Stopped",
                        "task_ids": task_ids,
                        "reason": if interrupted { "interrupted" } else { "stopped" },
                    })
                );
            } else if interrupted {
                println!("任务已停止（用户中断）");
            } else {
                println!("任务已被停止（task ids: {}）", ids(task_ids));
            }

            if interrupted { 130 } else { 6 }
        }
        RunOutcome::Disconnected { task_ids } => {
            if as_json {
                println!(
                    "{}",
                    json!({
                        "kind": "RunResult",
                        "result": "Disconnected",
                        "task_ids": task_ids,
                    })
                );
            } else {
                println!("设备掉线: 任务已停止（task ids: {}）", ids(task_ids));
            }

            // A lost device is a connection failure, even if the user had
            // already asked for a stop when it happened.
            5
        }
    }
}

fn ids(task_ids: &[i32]) -> String {
    task_ids
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The actor-level task error that is not a task failure (invalid parameters
/// or a lost connection) maps to its own exit code, so `6` stays reserved for
/// task-chain failures.
pub(crate) fn map_task_error(error: TaskError) -> AppError {
    match error {
        TaskError::Invalid(error) => AppError::InvalidTask {
            reason: error.to_string(),
        },
        TaskError::NotConnected => AppError::Connect(ConnectFailure::CoreFailed {
            detail: error.to_string(),
        }),
        other => AppError::TaskFailed {
            detail: other.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa::TaskSpecError;

    fn completed() -> RunOutcome {
        RunOutcome::Completed {
            task_ids: vec![1, 2],
        }
    }

    fn failed() -> RunOutcome {
        RunOutcome::Failed {
            task_ids: vec![1],
            reasons: vec!["StartUp: 等待主界面超时".to_owned()],
        }
    }

    fn stopped() -> RunOutcome {
        RunOutcome::Stopped { task_ids: vec![1] }
    }

    #[test]
    fn exit_codes_distinguish_completion_failure_and_interrupt() {
        assert_eq!(report(&completed(), false, true), 0);
        assert_eq!(report(&failed(), false, true), 6);
        assert_eq!(report(&failed(), true, true), 130);
        assert_eq!(report(&stopped(), true, true), 130);
        assert_eq!(report(&stopped(), false, true), 6);
    }

    #[test]
    fn a_device_drop_is_a_connect_failure() {
        assert_eq!(
            report(&RunOutcome::Disconnected { task_ids: vec![1] }, false, true),
            5
        );
    }

    #[test]
    fn invalid_task_errors_stay_configuration_errors() {
        let error = map_task_error(TaskError::Invalid(TaskSpecError::Empty));
        assert!(matches!(error, AppError::InvalidTask { .. }));
        assert_eq!(error.exit_code(), 2);

        let error = map_task_error(TaskError::StartRejected {
            reason: "AsstStart returned 0".to_owned(),
        });
        assert!(matches!(error, AppError::TaskFailed { .. }));
        assert_eq!(error.exit_code(), 6);
    }

    #[test]
    fn a_lost_connection_is_a_connect_failure_not_a_task_failure() {
        let error = map_task_error(TaskError::NotConnected);
        assert!(matches!(error, AppError::Connect(_)));
        assert_eq!(error.exit_code(), 5);
    }
}
