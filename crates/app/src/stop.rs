//! `maa4linux stop`: ask a running `run` to stop.
//!
//! The running process receives SIGTERM, which takes exactly the same path as
//! Ctrl-C inside `run`: `AsstStop`, wait for the terminal task-chain event,
//! then exit with `130` (or `6` when the chain had already failed).

use std::time::{Duration, Instant};

use crate::AppError;
use crate::config::Config;
use crate::paths::{Env, RuntimeLayout};
use crate::state;

/// How long `stop` waits for the target process to exit.
const WAIT: Duration = Duration::from_secs(35);
const POLL: Duration = Duration::from_millis(100);

pub fn run() -> Result<u8, AppError> {
    let env = Env::from_process();
    let config_path = env.config_path()?;
    let config = Config::load(&config_path).map_err(|source| AppError::Config {
        path: config_path.clone(),
        source,
    })?;
    let layout = RuntimeLayout::resolve(&config, &env)?;
    stop_in(&layout)
}

fn stop_in(layout: &RuntimeLayout) -> Result<u8, AppError> {
    let data_root = &layout.data_root;
    let path = state::run_state_path(data_root);
    let Some(saved) = state::read_run_state(data_root).map_err(|source| AppError::State {
        path: path.clone(),
        source,
    })?
    else {
        eprintln!("没有正在运行的 maa4linux run（{} 不存在）", path.display());
        return Ok(2);
    };

    if !state::is_running(saved.pid, saved.start_ticks) {
        eprintln!(
            "没有正在运行的 maa4linux run（pid {} 已退出，清理 {}）",
            saved.pid,
            path.display()
        );
        state::clear_run_state(data_root);
        return Ok(2);
    }

    println!(
        "正在停止 pid {}（设备 {}，启动于 {}）…",
        saved.pid, saved.device, saved.started_at
    );
    // SAFETY: the pid was just checked against its recorded start time.
    if unsafe { libc::kill(saved.pid as i32, libc::SIGTERM) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(AppError::Stop {
            detail: format!("cannot signal pid {}: {error}", saved.pid),
        });
    }

    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if !state::is_running(saved.pid, saved.start_ticks) {
            println!("已停止 pid {}", saved.pid);
            state::clear_run_state(data_root);
            return Ok(0);
        }
        std::thread::sleep(POLL);
    }

    Err(AppError::Stop {
        detail: format!(
            "pid {} did not exit within {}s; it may still be stopping",
            saved.pid,
            WAIT.as_secs()
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn layout_at(root: &Path) -> RuntimeLayout {
        RuntimeLayout {
            config_path: root.join("config.json"),
            data_root: root.to_path_buf(),
            runtime_root: root.join("runtime"),
        }
    }

    #[test]
    fn nothing_running_is_reported_with_exit_code_two() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(stop_in(&layout_at(dir.path())).expect("stop"), 2);
    }

    #[test]
    fn a_stale_pid_is_cleaned_up_and_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stale = state::RunState {
            pid: u32::MAX,
            device: "emulator-5554".to_owned(),
            started_at: "2026-12-10T20:00:00Z".to_owned(),
            start_ticks: 1,
        };
        state::write_run_state(dir.path(), &stale).expect("write state");

        assert_eq!(stop_in(&layout_at(dir.path())).expect("stop"), 2);
        assert!(!state::run_state_path(dir.path()).exists());
    }

    #[test]
    fn a_running_process_receives_sigterm() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let running = state::RunState {
            pid: child.id(),
            device: "emulator-5554".to_owned(),
            started_at: "2026-12-10T20:00:00Z".to_owned(),
            start_ticks: state::process_start_ticks(child.id()).expect("/proc"),
        };
        state::write_run_state(dir.path(), &running).expect("write state");

        assert_eq!(stop_in(&layout_at(dir.path())).expect("stop"), 0);
        child.wait().expect("reap sleep");
        assert!(!state::run_state_path(dir.path()).exists());
    }
}
