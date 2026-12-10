//! End-to-end tests for `maa4linux run`.

mod common;

use std::fs;
use std::io::BufRead;
use std::path::Path;
use std::process::Stdio;

use common::{TestEnv, run, stderr, stdout};

#[test]
fn run_help_lists_task_specs_and_flags() {
    let env = TestEnv::new();
    let output = run(env.command().args(["run", "--help"]));

    assert_eq!(output.status.code(), Some(0));
    let help = stdout(&output);
    for needle in [
        "--task <spec>",
        "StartUp",
        "Fight{stage=\"1-7\",times=6",
        "series",
        "medicine",
        "stone",
        "--address",
        "--json",
    ] {
        assert!(help.contains(needle), "missing {needle} in:\n{help}");
    }
}

#[test]
fn missing_task_exits_2() {
    let env = TestEnv::new();
    let output = run(env.command().args(["run"]));

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("--task"), "{}", stderr(&output));
}

/// Invalid parameters are configuration errors (exit 2) and are rejected
/// before the runtime is even resolved, so no core can be loaded.
#[test]
fn invalid_task_parameters_exit_2_without_touching_the_runtime() {
    let env = TestEnv::new();

    let cases = [
        (r#"Fight{stage="",times=6}"#, vec!["stage"]),
        (r#"Fight{stage="1-7",times=0}"#, vec!["times"]),
        (
            r#"Fight{stage="1-7",medicine=1,stone=1}"#,
            vec!["medicine", "stone"],
        ),
        (r#"Fight{stage="1-7",series=11}"#, vec!["series"]),
        ("Recruit", vec!["Recruit"]),
    ];

    for (spec, needles) in cases {
        let output = run(env.command().args(["run", "--task", spec]));
        let message = stderr(&output);

        assert_eq!(output.status.code(), Some(2), "{spec}: {message}");
        for needle in needles {
            assert!(
                message.contains(needle),
                "{spec}: missing `{needle}` in: {message}"
            );
        }
        assert!(
            message.contains("run `maa4linux run --help`"),
            "{spec}: {message}"
        );
        // Missing runtime would exit 3 and mention runtime install; reaching
        // that message would mean the invalid spec was not rejected locally.
        assert!(
            !message.contains("maa4linux runtime install"),
            "{spec}: reached the runtime check: {message}"
        );
    }
}

#[test]
fn an_invalid_task_does_not_require_an_installed_runtime() {
    let env = TestEnv::new();
    let output = run(env
        .command()
        .args(["run", "--task", r#"Fight{stage="",times=6}"#]));

    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("stage"), "{}", stderr(&output));
}

fn use_test_runtime(env: &TestEnv) -> Option<String> {
    let root = std::env::var_os("MAA4LINUX_TEST_RUNTIME")?;
    env.write_config(&format!(
        r#"{{"runtime":{{"root":{}}}}}"#,
        serde_json::to_string(Path::new(&root)).expect("json path")
    ));
    Some(root.to_string_lossy().into_owned())
}

fn address() -> String {
    std::env::var("MAA4LINUX_TEST_ADDRESS").unwrap_or_else(|_| "emulator-5554".to_owned())
}

/// Real StartUp run. The acceptance allows the task to stop at the login
/// screen, so exit 0 (completed) and 6 (timed out waiting for the main
/// screen) are both informative; the assertion is the readable terminal line.
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME and a connected device"]
fn real_run_startup_reports_a_terminal_state() {
    let env = TestEnv::new();
    if use_test_runtime(&env).is_none() {
        return;
    }

    let address = address();
    let output = run(env.command().args([
        "run",
        "--task",
        "StartUp",
        "--address",
        address.as_str(),
        "--timeout",
        "60",
    ]));

    assert!(
        matches!(output.status.code(), Some(0) | Some(6)),
        "exit {:?}, stderr: {}",
        output.status.code(),
        stderr(&output)
    );
    let stdout = stdout(&output);
    assert!(
        stdout.contains("AllTasksCompleted") || stdout.contains("任务失败"),
        "{stdout}"
    );
    assert!(stdout.contains("StartUp"), "{stdout}");
}

/// `Fight` parameters must be accepted by the core (task id != 0).
///
/// The game may be sitting at the login screen, so the chain itself is
/// allowed to fail; the acceptance point is the non-zero task id printed
/// after `AsstAppendTask`.
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME and a connected device"]
fn real_run_fight_is_accepted_by_the_core() {
    let env = TestEnv::new();
    if use_test_runtime(&env).is_none() {
        return;
    }

    let address = address();
    let output = run(env.command().args([
        "run",
        "--task",
        r#"Fight{stage="1-7",times=6}"#,
        "--address",
        address.as_str(),
        "--timeout",
        "60",
    ]));

    let stdout = stdout(&output);
    assert!(stdout.contains("tasks:"), "{stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("tasks:") && line.contains('1')),
        "{stdout}"
    );
    assert!(
        matches!(output.status.code(), Some(0) | Some(6)),
        "exit {:?}, stderr: {}",
        output.status.code(),
        stderr(&output)
    );
}

/// Ctrl-C must send `AsstStop`, wait for the terminal event and exit 130.
/// StartUp is used because it reliably stays alive long enough to interrupt.
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME and a connected device"]
fn real_run_ctrl_c_stops_the_task_and_exits_130() {
    let env = TestEnv::new();
    if use_test_runtime(&env).is_none() {
        return;
    }

    let address = address();
    let mut child = env
        .command()
        .args([
            "run",
            "--task",
            "StartUp",
            "--address",
            address.as_str(),
            "--timeout",
            "60",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn maa4linux run");

    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("stdout"));
    let mut seen = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if stdout.read_line(&mut line).expect("read stdout") == 0 {
            break;
        }
        seen.push_str(&line);
        if line.contains("tasks:") {
            break;
        }
    }

    assert!(seen.contains("tasks:"), "{seen}");

    // SAFETY: the pid is our live child, SIGINT is handled by the CLI.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGINT);
    }

    loop {
        line.clear();
        if stdout.read_line(&mut line).expect("read stdout") == 0 {
            break;
        }
        seen.push_str(&line);
    }
    let status = child.wait().expect("wait for maa4linux run");

    assert_eq!(status.code(), Some(130), "output:\n{seen}");
    assert!(seen.contains("收到 Ctrl-C"), "{seen}");
    assert!(
        seen.contains("任务已停止") || seen.contains("TaskChainStopped"),
        "{seen}"
    );
}

/// A JSON run keeps stdout parseable: every line is one JSON object.
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME and a connected device"]
fn real_run_json_lines_are_parseable() {
    let env = TestEnv::new();
    if use_test_runtime(&env).is_none() {
        return;
    }

    let address = address();
    let output = run(env.command().args([
        "run",
        "--task",
        "StartUp",
        "--address",
        address.as_str(),
        "--timeout",
        "60",
        "--json",
    ]));

    assert!(
        matches!(output.status.code(), Some(0) | Some(6)),
        "stderr: {}",
        stderr(&output)
    );
    let stdout = stdout(&output);
    let mut saw_result = false;
    for line in stdout.lines() {
        let value: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}"));
        if value["kind"] == "RunResult" {
            saw_result = true;
        }
    }
    assert!(saw_result, "{stdout}");
    assert!(stdout.contains("\"kind\":\"TaskChain\""), "{stdout}");
}

#[test]
fn run_does_not_write_to_the_real_data_directory() {
    // Guard against a test accidentally forgetting TestEnv and touching
    // ~/.local/share/maa4linux.
    let env = TestEnv::new();
    let output = run(env
        .command()
        .args(["run", "--task", r#"Fight{stage="",times=6}"#]));
    assert_eq!(output.status.code(), Some(2));
    assert!(
        !env.data_root().exists(),
        "{:?} was created",
        env.data_root()
    );
    let _ = fs::metadata(env.root());
}
