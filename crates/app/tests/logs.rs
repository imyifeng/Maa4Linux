//! End-to-end tests for `maa4linux logs`.

mod common;

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::{TestEnv, run, stderr, stdout};
use serde_json::Value;

fn log_path(env: &TestEnv) -> PathBuf {
    env.data_root().join("user").join("debug").join("asst.log")
}

fn write_log(env: &TestEnv, text: &str) {
    let path = log_path(env);
    fs::create_dir_all(path.parent().expect("log parent")).expect("log dir");
    fs::write(path, text).expect("write log");
}

fn append_log(env: &TestEnv, text: &str) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(log_path(env))
        .expect("open log");
    file.write_all(text.as_bytes()).expect("append log");
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn next_line(receiver: &mpsc::Receiver<String>) -> String {
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("a log line should arrive")
}

#[test]
fn logs_prints_the_existing_file_and_json_lines_parse() {
    let env = TestEnv::new();
    write_log(
        &env,
        "[2026-12-10 19:43:04.418][TRC][Px54759][Tx63168] first\n\
         [2026-12-10 19:43:04.419][INF][Px54759][Tx63168] second\n",
    );

    let output = run(env.command().args(["logs", "--json"]));
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));

    let text = stdout(&output);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");

    let first: Value = serde_json::from_str(lines[0]).expect("first line is JSON");
    assert_eq!(first["level"], "TRC");
    assert_eq!(first["message"], "first");
    assert_eq!(first["time"], "2026-12-10 19:43:04.418");

    let second: Value = serde_json::from_str(lines[1]).expect("second line is JSON");
    assert_eq!(second["level"], "INF");
    assert_eq!(second["message"], "second");
}

#[test]
fn logs_without_a_file_points_at_the_missing_log() {
    let env = TestEnv::new();
    let output = run(env.command().args(["logs"]));

    assert_eq!(output.status.code(), Some(3));
    assert!(stderr(&output).contains("asst.log"), "{}", stderr(&output));
}

#[test]
fn logs_follow_streams_appends_and_survives_rotation() {
    let env = TestEnv::new();
    write_log(&env, "one\n");

    let mut child = env
        .command()
        .args(["logs", "-f"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn logs -f");
    let stdout = child.stdout.take().expect("stdout pipe");
    let mut child = ChildGuard(child);

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    assert_eq!(next_line(&receiver), "one");

    append_log(&env, "two\n");
    assert_eq!(next_line(&receiver), "two");

    // Rotation: the live file is renamed away and a fresh one takes its place.
    let backup = log_path(&env).with_file_name("asst.bak.log");
    fs::rename(log_path(&env), &backup).expect("rotate log");
    write_log(&env, "three\n");
    assert_eq!(next_line(&receiver), "three");

    append_log(&env, "four\n");
    assert_eq!(next_line(&receiver), "four");

    let _ = child.0.kill();
}
