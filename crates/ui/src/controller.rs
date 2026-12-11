//! Pure UI logic: formatting and startup gates.
//!
//! Nothing here depends on GPUI, so it can be tested without opening a window.

use std::path::Path;
use std::time::Duration;

use maa::{TaskSpec, TaskType};
use maa4linux::config::TaskConfig;
use maa4linux::runtime::{RuntimeError, RuntimeReport};

/// The enabled tasks of a queue, in execution order.
///
/// Disabled cards are dropped (the core must not receive them at all) and
/// task types this client does not know are skipped and reported, so a
/// hand-edited config cannot make the plan silently wrong.
#[derive(Debug, Clone, PartialEq)]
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
}
