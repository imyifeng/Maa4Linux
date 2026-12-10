//! End-to-end tests for `maa4linux connect`.

mod common;

use std::fs;
use std::path::Path;

use common::{TestEnv, run, stderr, stdout};

#[test]
fn connect_help_lists_the_flags() {
    let env = TestEnv::new();
    let output = run(env.command().args(["connect", "--help"]));

    assert_eq!(output.status.code(), Some(0));
    let stdout = stdout(&output);
    for flag in [
        "--address",
        "--serial",
        "--adb-path",
        "--config",
        "--touch-mode",
        "--timeout",
        "--screencap",
        "--follow",
        "--json",
    ] {
        assert!(stdout.contains(flag), "missing {flag} in:\n{stdout}");
    }
}

#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME"]
fn a_cli_adb_path_overrides_the_config_file() {
    let env = TestEnv::new();
    let Some(root) = std::env::var_os("MAA4LINUX_TEST_RUNTIME") else {
        return;
    };
    env.write_config(&format!(
        r#"{{"runtime":{{"root":{}}},"connection":{{"adb_path":"/from-config/adb","address":"emulator-5554"}}}}"#,
        serde_json::to_string(Path::new(&root)).expect("json path")
    ));

    let output = run(env
        .command()
        .args(["connect", "--adb-path", "/from-cli/adb"]));

    assert_eq!(output.status.code(), Some(5), "stderr: {}", stderr(&output));
    let stderr = stderr(&output);
    assert!(stderr.contains("/from-cli/adb"), "{stderr}");
    assert!(!stderr.contains("/from-config/adb"), "{stderr}");
}

/// Real connection to the emulator or device named by `MAA4LINUX_TEST_ADDRESS`.
///
/// Run with:
/// `MAA4LINUX_TEST_RUNTIME=... MAA4LINUX_TEST_ADDRESS=emulator-5554 \
///  cargo test -p maa4linux --test connect -- --ignored`
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME and MAA4LINUX_TEST_ADDRESS"]
fn real_connect_saves_a_valid_png() {
    let env = TestEnv::new();
    assert!(env.use_test_runtime(), "set MAA4LINUX_TEST_RUNTIME");
    let address = std::env::var("MAA4LINUX_TEST_ADDRESS")
        .expect("set MAA4LINUX_TEST_ADDRESS to a serial or host:port");

    let png = env.data_home.join("connected.png");
    let output = run(env.command().args([
        "connect",
        "--address",
        &address,
        "--screencap",
        png.to_str().expect("utf-8 path"),
    ]));

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let stdout = stdout(&output);
    assert!(stdout.contains("connected:"), "{stdout}");
    assert!(stdout.contains(&address), "{stdout}");

    let bytes = fs::read(&png).expect("screenshot file");
    assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]));
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("width"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("height"));
    assert!(width > 0 && height > 0, "{width}x{height}");
}

#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME"]
fn a_missing_adb_exits_5_with_a_readable_reason() {
    let env = TestEnv::new();
    assert!(env.use_test_runtime(), "set MAA4LINUX_TEST_RUNTIME");

    let output = run(env.command().args([
        "connect",
        "--address",
        "emulator-5554",
        "--adb-path",
        "/definitely/not/here/adb",
    ]));

    assert_eq!(output.status.code(), Some(5), "stderr: {}", stderr(&output));
    let stderr = stderr(&output);
    assert!(stderr.contains("adb not found"), "{stderr}");
    assert!(stderr.contains("next:"), "{stderr}");
}

#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME"]
fn a_refused_address_exits_5_with_a_different_reason() {
    let env = TestEnv::new();
    assert!(env.use_test_runtime(), "set MAA4LINUX_TEST_RUNTIME");

    let output =
        run(env
            .command()
            .args(["connect", "--address", "127.0.0.1:5999", "--timeout", "10"]));

    assert_eq!(output.status.code(), Some(5), "stderr: {}", stderr(&output));
    let stderr = stderr(&output);
    assert!(
        stderr.contains("cannot reach 127.0.0.1:5999")
            || stderr.contains("did not respond while probing"),
        "{stderr}"
    );
    assert!(!stderr.contains("adb not found"), "{stderr}");
}

#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME"]
fn a_hung_adb_hits_the_configured_timeout() {
    let env = TestEnv::new();
    assert!(env.use_test_runtime(), "set MAA4LINUX_TEST_RUNTIME");
    let adb = env.hanging_adb();

    let output = run(env.command().args([
        "connect",
        "--address",
        "127.0.0.1:5999",
        "--adb-path",
        adb.to_str().expect("utf-8 path"),
        "--timeout",
        "2",
    ]));

    assert_eq!(output.status.code(), Some(5), "stderr: {}", stderr(&output));
    let stderr = stderr(&output);
    assert!(stderr.contains("connect timed out after 2s"), "{stderr}");
}

#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME"]
fn the_config_file_supplies_the_connection_settings() {
    let env = TestEnv::new();
    let Some(root) = std::env::var_os("MAA4LINUX_TEST_RUNTIME") else {
        return;
    };
    let adb = env.hanging_adb();
    env.write_config(&format!(
        r#"{{"runtime":{{"root":{}}},"connection":{{"address":"127.0.0.1:5999","adb_path":{},"timeout_seconds":1}}}}"#,
        serde_json::to_string(Path::new(&root)).expect("json path"),
        serde_json::to_string(&adb).expect("json path")
    ));

    let output = run(env.command().arg("connect"));

    assert_eq!(output.status.code(), Some(5), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("127.0.0.1:5999"),
        "{}",
        stdout(&output)
    );
    assert!(
        stderr(&output).contains("connect timed out after 1s"),
        "{}",
        stderr(&output)
    );
}
