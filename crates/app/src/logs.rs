//! `maa4linux logs`: incremental reader for `<data>/user/debug/asst.log`.
//!
//! Reads by byte offset and only prints bytes it has not printed before, so
//! `-f` behaves like `tail -f` without repeating history. MaaCore rotates
//! `asst.log` to `asst.bak.log` by renaming it; the reader notices the inode
//! change, drains the old handle, then continues at the start of the new file.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::AppError;
use crate::cli::LogsArgs;
use crate::paths::Env;

/// Poll interval while following; same order as the core's own flush cadence.
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub fn run(args: LogsArgs) -> Result<(), AppError> {
    let env = Env::from_process();
    let path = log_path(&env.data_root()?);

    if !args.follow && !path.is_file() {
        return Err(AppError::LogMissing { path });
    }

    let mut tailer = Tailer::new(path.clone());
    let printer = Printer { json: args.json };

    if !args.follow {
        let lines = tailer.poll(true).map_err(|source| AppError::Log {
            path: path.clone(),
            source,
        })?;
        return printer.print_all(&lines).map_err(|source| AppError::Log {
            path: path.clone(),
            source,
        });
    }

    loop {
        let lines = tailer.poll(false).map_err(|source| AppError::Log {
            path: path.clone(),
            source,
        })?;
        if let Err(source) = printer.print_all(&lines) {
            return Err(AppError::Log { path, source });
        }
        thread::sleep(POLL_INTERVAL);
    }
}

struct Printer {
    json: bool,
}

impl Printer {
    fn print_all(&self, lines: &[String]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }

        let stdout = io::stdout();
        let mut output = stdout.lock();
        for line in lines {
            if self.json {
                writeln!(output, "{}", log_json(line))?;
            } else {
                writeln!(output, "{line}")?;
            }
        }
        output.flush()
    }
}

/// One JSON object per log line, always parseable by `jq -c .`.
fn log_json(line: &str) -> String {
    let (time, level, message) = parse_line(line);
    json!({
        "time": time,
        "level": level,
        "message": message,
        "raw": line,
    })
    .to_string()
}

/// Split `[time][LEVEL][Px..][Tx..] message` without losing the raw line.
fn parse_line(line: &str) -> (String, String, String) {
    let mut rest = line;
    let mut parts: Vec<&str> = Vec::new();

    for _ in 0..4 {
        if !rest.starts_with('[') {
            break;
        }
        let Some(close) = rest.find(']') else {
            break;
        };
        parts.push(&rest[1..close]);
        rest = &rest[close + 1..];
    }

    let time = parts.first().copied().unwrap_or_default().to_owned();
    let level = parts.get(1).copied().unwrap_or_default().to_owned();
    let message = if parts.len() >= 2 {
        rest.trim_start().to_owned()
    } else {
        line.to_owned()
    };

    (time, level, message)
}

/// Offset-based reader that survives appends, truncation and rotation.
pub struct Tailer {
    path: PathBuf,
    file: Option<File>,
    offset: u64,
    inode: Option<u64>,
    pending: Vec<u8>,
}

impl Tailer {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            file: None,
            offset: 0,
            inode: None,
            pending: Vec::new(),
        }
    }

    /// Read everything that arrived since the previous poll.
    ///
    /// `flush_partial` emits a trailing line without a newline (useful for a
    /// one-shot read); while following, partial lines stay buffered.
    pub fn poll(&mut self, flush_partial: bool) -> io::Result<Vec<String>> {
        let mut lines = Vec::new();

        self.detect_rotation(&mut lines)?;
        self.open_if_missing()?;
        self.reset_after_truncation()?;
        self.read_available(&mut lines, flush_partial)?;

        Ok(lines)
    }

    fn detect_rotation(&mut self, lines: &mut Vec<String>) -> io::Result<()> {
        let Some(current_inode) = self.inode else {
            return Ok(());
        };
        let Ok(metadata) = fs::metadata(&self.path) else {
            // The path vanished (or was renamed); keep the old handle open and
            // wait for a replacement to appear.
            return Ok(());
        };
        if metadata.ino() == current_inode {
            return Ok(());
        }

        // Drain the renamed file through the still-open handle before moving
        // to the new inode, so lines written just before rotation are not lost.
        self.read_available(lines, true)?;
        self.file = None;
        self.offset = 0;
        self.inode = None;
        self.pending.clear();

        Ok(())
    }

    fn open_if_missing(&mut self) -> io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }

        match File::open(&self.path) {
            Ok(file) => {
                let inode = file.metadata()?.ino();
                self.inode = Some(inode);
                self.offset = 0;
                self.file = Some(file);
                self.pending.clear();
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn reset_after_truncation(&mut self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
            self.pending.clear();
        }
        Ok(())
    }

    fn read_available(&mut self, lines: &mut Vec<String>, flush_partial: bool) -> io::Result<()> {
        let Some(file) = &mut self.file else {
            return Ok(());
        };

        file.seek(SeekFrom::Start(self.offset))?;
        let mut buffer = [0u8; 8192];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            self.pending.extend_from_slice(&buffer[..read]);
            self.offset += read as u64;
        }

        self.take_lines(lines, flush_partial);
        Ok(())
    }

    fn take_lines(&mut self, lines: &mut Vec<String>, flush_partial: bool) {
        let mut line_start = 0;
        let mut index = 0;

        while index < self.pending.len() {
            if self.pending[index] == b'\n' {
                let mut end = index;
                if end > line_start && self.pending[end - 1] == b'\r' {
                    end -= 1;
                }
                lines.push(String::from_utf8_lossy(&self.pending[line_start..end]).into_owned());
                line_start = index + 1;
            }
            index += 1;
        }

        if line_start > 0 {
            self.pending.drain(..line_start);
        }
        if flush_partial && !self.pending.is_empty() {
            lines.push(String::from_utf8_lossy(&self.pending).into_owned());
            self.pending.clear();
        }
    }
}

/// Location used by `logs`, exposed for tests and error messages.
pub fn log_path(data_root: &Path) -> PathBuf {
    data_root.join("user").join("debug").join("asst.log")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn append(path: &Path, text: &str) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open log");
        file.write_all(text.as_bytes()).expect("append log");
    }

    #[test]
    fn parses_maa_log_lines() {
        let (time, level, message) = parse_line(
            "[2026-12-10 19:43:04.418][TRC][Px54759][Tx63168] asst::AdbController::~AdbController | enter",
        );
        assert_eq!(time, "2026-12-10 19:43:04.418");
        assert_eq!(level, "TRC");
        assert_eq!(message, "asst::AdbController::~AdbController | enter");

        let (time, level, message) = parse_line("plain text");
        assert_eq!(
            (time.as_str(), level.as_str(), message.as_str()),
            ("", "", "plain text")
        );
    }

    #[test]
    fn json_output_keeps_every_line_parseable() {
        let value: Value =
            serde_json::from_str(&log_json("[t][INF][Px1][Tx2] hello \"world\"")).expect("json");
        assert_eq!(value["time"], "t");
        assert_eq!(value["level"], "INF");
        assert_eq!(value["message"], "hello \"world\"");
        assert_eq!(value["raw"], "[t][INF][Px1][Tx2] hello \"world\"");

        let value: Value = serde_json::from_str(&log_json("not a maa line")).expect("json");
        assert_eq!(value["message"], "not a maa line");
    }

    #[test]
    fn reads_existing_content_once_then_only_appends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");
        fs::write(&path, "one\ntwo\n").expect("write");

        let mut tailer = Tailer::new(&path);
        assert_eq!(tailer.poll(false).expect("first poll"), ["one", "two"]);
        assert!(tailer.poll(false).expect("second poll").is_empty());

        append(&path, "three\n");
        assert_eq!(tailer.poll(false).expect("append poll"), ["three"]);
    }

    #[test]
    fn buffers_partial_lines_until_newline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");
        fs::write(&path, "partial").expect("write");

        let mut tailer = Tailer::new(&path);
        assert!(tailer.poll(false).expect("first poll").is_empty());
        append(&path, " line\n");
        assert_eq!(tailer.poll(false).expect("second poll"), ["partial line"]);
    }

    #[test]
    fn flush_partial_emits_a_line_without_a_newline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");
        fs::write(&path, "no newline").expect("write");

        let mut tailer = Tailer::new(&path);
        assert_eq!(tailer.poll(true).expect("poll"), ["no newline"]);
    }

    #[test]
    fn follows_the_new_file_after_rotation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");
        fs::write(&path, "before\n").expect("write");

        let mut tailer = Tailer::new(&path);
        assert_eq!(tailer.poll(false).expect("first poll"), ["before"]);

        // A line lands just before rotation and is still readable through the
        // old handle.
        append(&path, "tail-before-rotation\n");
        let backup = dir.path().join("asst.bak.log");
        fs::rename(&path, &backup).expect("rotate");
        fs::write(&path, "after\n").expect("new log");

        assert_eq!(
            tailer.poll(false).expect("rotation poll"),
            ["tail-before-rotation", "after"]
        );
        append(&path, "more-after\n");
        assert_eq!(tailer.poll(false).expect("append poll"), ["more-after"]);
    }

    #[test]
    fn restarts_from_zero_after_truncation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");
        fs::write(&path, "one\ntwo\n").expect("write");

        let mut tailer = Tailer::new(&path);
        assert_eq!(tailer.poll(false).expect("first poll"), ["one", "two"]);

        fs::write(&path, "three\n").expect("truncate");
        assert_eq!(tailer.poll(false).expect("truncate poll"), ["three"]);
    }

    #[test]
    fn waits_for_the_file_to_appear() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("asst.log");

        let mut tailer = Tailer::new(&path);
        assert!(tailer.poll(false).expect("missing poll").is_empty());

        fs::write(&path, "created\n").expect("write");
        assert_eq!(tailer.poll(false).expect("created poll"), ["created"]);
    }

    #[test]
    fn log_path_is_under_the_data_root() {
        assert_eq!(
            log_path(Path::new("/data")),
            Path::new("/data/user/debug/asst.log")
        );
    }
}
