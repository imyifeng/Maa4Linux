//! Local state shared between `run` and `stop`.
//!
//! `run` records its pid, the device address and the process start time in
//! `<data>/run.pid`. `stop` only signals the process when the recorded start
//! time still matches, which keeps a recycled pid from hitting an unrelated
//! program.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// What `run` leaves behind for `stop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    pub pid: u32,
    pub device: String,
    pub started_at: String,
    /// Field 22 of `/proc/<pid>/stat`: clock ticks since boot.
    pub start_ticks: u64,
}

impl RunState {
    /// Capture the current process. `None` when `/proc` is unavailable.
    pub fn current(device: impl Into<String>) -> Option<Self> {
        let pid = std::process::id();
        Some(Self {
            pid,
            device: device.into(),
            started_at: crate::runtime::install::utc_now(),
            start_ticks: process_start_ticks(pid)?,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "pid": self.pid,
            "device": self.device,
            "started_at": self.started_at,
            "start_ticks": self.start_ticks,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            pid: value.get("pid")?.as_u64()?.try_into().ok()?,
            device: value.get("device")?.as_str()?.to_owned(),
            started_at: value.get("started_at")?.as_str()?.to_owned(),
            start_ticks: value.get("start_ticks")?.as_u64()?,
        })
    }
}

pub fn run_state_path(data_root: &Path) -> PathBuf {
    data_root.join("run.pid")
}

/// Write the state atomically so `stop` never reads a half-written file.
pub fn write_run_state(data_root: &Path, state: &RunState) -> io::Result<()> {
    let path = run_state_path(data_root);
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, state.to_json().to_string())?;
    fs::rename(&temporary, &path)
}

pub fn read_run_state(data_root: &Path) -> io::Result<Option<RunState>> {
    let path = run_state_path(data_root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid {}: {error}", path.display()),
        )
    })?;
    Ok(RunState::from_json(&value))
}

pub fn clear_run_state(data_root: &Path) {
    let _ = fs::remove_file(run_state_path(data_root));
}

/// `(state, start ticks)` from `/proc/<pid>/stat`, without requiring a signal.
pub fn process_status(pid: u32) -> Option<(char, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name is in parentheses and may contain spaces; everything
    // after the last `)` is space-separated fields starting at field 3.
    let rest = stat.rsplit_once(')')?.1.trim_start();
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let start_ticks = fields.nth(18)?.parse().ok()?;
    Some((state, start_ticks))
}

pub fn process_start_ticks(pid: u32) -> Option<u64> {
    process_status(pid).map(|(_, start_ticks)| start_ticks)
}

/// Whether the pid is still the same live (non-zombie) process.
pub fn is_running(pid: u32, start_ticks: u64) -> bool {
    matches!(process_status(pid), Some((state, ticks)) if state != 'Z' && ticks == start_ticks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_state_round_trips_through_json() {
        let state = RunState {
            pid: 4242,
            device: "emulator-5554".to_owned(),
            started_at: "2026-12-10T20:00:00Z".to_owned(),
            start_ticks: 12345,
        };
        assert_eq!(RunState::from_json(&state.to_json()), Some(state));
    }

    #[test]
    fn the_state_file_lives_at_the_data_root() {
        assert_eq!(
            run_state_path(Path::new("/data")),
            Path::new("/data/run.pid")
        );
    }

    #[test]
    fn the_current_process_reports_its_own_start_time() {
        let pid = std::process::id();
        let ticks = process_start_ticks(pid).expect("/proc");
        assert!(is_running(pid, ticks));
        assert!(!is_running(pid, ticks + 1));
        assert!(!is_running(u32::MAX, ticks));
    }
}
