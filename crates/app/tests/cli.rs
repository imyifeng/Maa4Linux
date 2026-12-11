//! End-to-end tests for the `maa4linux` binary.

mod common;

use std::fs;
use std::path::Path;

use common::{TestEnv, run, stderr};
use serde_json::Value;

#[test]
fn missing_runtime_exits_3_and_suggests_install() {
    let env = TestEnv::new();
    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(3));
    let message = stderr(&output);
    assert!(
        message.contains(&env.runtime_root().display().to_string()),
        "{message}"
    );
    assert!(message.contains("maa4linux runtime install"), "{message}");
}

#[test]
fn missing_library_exits_3_and_names_the_library() {
    let env = TestEnv::new();
    env.create_runtime_directory();
    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(3));
    let message = stderr(&output);
    assert!(message.contains("libMaaCore.so"), "{message}");
    assert!(message.contains("maa4linux runtime install"), "{message}");
}

#[test]
fn missing_resource_tasks_exits_3() {
    let env = TestEnv::new();
    env.create_broken_runtime_with_library();
    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(3));
    let message = stderr(&output);
    assert!(message.contains("resource/tasks"), "{message}");
    assert!(message.contains("maa4linux runtime install"), "{message}");
}

#[test]
fn data_dir_pointing_at_a_package_is_used_directly() {
    let env = TestEnv::new();
    let package = env.root().join("existing-maa");
    fs::create_dir_all(&package).expect("package");
    fs::write(package.join("libMaaCore.so"), b"not a real ELF").expect("fake lib");

    let output = run(env
        .command()
        .env("MAA4LINUX_DATA_DIR", &package)
        .args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(3));
    let message = stderr(&output);
    assert!(
        message.contains(&package.display().to_string()),
        "{message}"
    );
    assert!(message.contains("resource/tasks"), "{message}");
}

#[test]
fn invalid_touch_mode_exits_2_and_names_field_and_expected_values() {
    let env = TestEnv::new();
    env.write_config(r#"{"connection":{"touch_mode":"bogus"}}"#);

    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(2));
    let message = stderr(&output);
    assert!(message.contains("invalid config at"), "{message}");
    assert!(message.contains("connection.touch_mode"), "{message}");
    assert!(message.contains("maatouch"), "{message}");
    assert!(message.contains("minitouch"), "{message}");
    assert!(message.contains("adb"), "{message}");
}

#[test]
fn malformed_json_exits_2() {
    let env = TestEnv::new();
    env.write_config("{ not json");

    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("invalid JSON"));
}

#[test]
fn unsupported_schema_version_exits_2() {
    let env = TestEnv::new();
    env.write_config(r#"{"version":3}"#);

    let output = run(env.command().args(["runtime", "info"]));

    assert_eq!(output.status.code(), Some(2));
    let message = stderr(&output);
    assert!(message.contains("version"), "{message}");
    assert!(message.contains("the integer 1 or 2"), "{message}");
}

#[test]
fn help_exits_0() {
    let env = TestEnv::new();
    let output = run(env.command().arg("--help"));

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("runtime info"), "{stdout}");
}

/// Real dlopen against an unpacked official package.
///
/// Run with:
/// `MAA4LINUX_TEST_RUNTIME=/path/to/maa cargo test -p maa4linux --test cli -- --ignored`
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME pointing at an unpacked MAA Linux package"]
fn real_runtime_info_prints_version_as_human_and_json() {
    let root = std::env::var_os("MAA4LINUX_TEST_RUNTIME")
        .expect("set MAA4LINUX_TEST_RUNTIME to an unpacked MAA Linux package");
    let root = Path::new(&root);

    let env = TestEnv::new();
    env.write_config(&format!(
        r#"{{"runtime":{{"root":{}}}}}"#,
        serde_json::to_string(&root).expect("json path")
    ));

    let human = run(env.command().args(["runtime", "info"]));
    assert!(
        human.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains(root.to_string_lossy().as_ref()), "{stdout}");
    assert!(stdout.contains("v6.23.3"), "{stdout}");

    let json = run(env.command().args(["runtime", "info", "--json"]));
    assert!(
        json.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&json.stderr)
    );
    let stdout = String::from_utf8_lossy(&json.stdout);
    assert_eq!(stdout.lines().count(), 1, "{stdout}");

    let value: Value = serde_json::from_str(stdout.trim()).expect("one JSON object");
    assert_eq!(value["runtime_root"], root.to_string_lossy().as_ref());
    assert_eq!(value["core_version"], "v6.23.3");
    assert!(value.get("installed_at").is_some(), "{value}");
    assert!(value["lib_path"].as_str().is_some(), "{value}");
}
