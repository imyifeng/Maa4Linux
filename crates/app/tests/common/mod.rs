//! Shared helpers for the CLI integration tests.

#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

pub const BIN: &str = env!("CARGO_BIN_EXE_maa4linux");

pub struct TestEnv {
    directory: TempDir,
    pub config_home: PathBuf,
    pub data_home: PathBuf,
    pub home: PathBuf,
    data_dir: Option<PathBuf>,
    runtime_root: Option<PathBuf>,
}

impl TestEnv {
    pub fn new() -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();

        Self {
            config_home: base.join("config"),
            data_home: base.join("data"),
            home: base.join("home"),
            directory,
            data_dir: None,
            runtime_root: None,
        }
    }

    /// Point `MAA4LINUX_DATA_DIR` at an explicit directory instead of the
    /// XDG-derived default.
    pub fn use_data_dir(&mut self, path: impl Into<PathBuf>) {
        self.data_dir = Some(path.into());
    }

    /// Point `MAA4LINUX_RUNTIME_ROOT` at an explicit unpacked MAA directory.
    pub fn use_runtime_root(&mut self, path: impl Into<PathBuf>) {
        self.runtime_root = Some(path.into());
    }

    /// Scratch directory that survives for the whole test.
    pub fn root(&self) -> &Path {
        self.directory.path()
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("HOME", &self.home)
            .env_remove("MAA4LINUX_RELEASE_API");
        match &self.data_dir {
            Some(path) => {
                command.env("MAA4LINUX_DATA_DIR", path);
            }
            None => {
                command.env_remove("MAA4LINUX_DATA_DIR");
            }
        }
        match &self.runtime_root {
            Some(path) => {
                command.env("MAA4LINUX_RUNTIME_ROOT", path);
            }
            None => {
                command.env_remove("MAA4LINUX_RUNTIME_ROOT");
            }
        }
        command
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_home.join("maa4linux").join("config.json")
    }

    pub fn write_config(&self, json: &str) {
        let path = self.config_path();
        fs::create_dir_all(path.parent().expect("config parent")).expect("config dir");
        fs::write(path, json).expect("write config");
    }

    pub fn data_root(&self) -> PathBuf {
        self.data_dir
            .clone()
            .unwrap_or_else(|| self.data_home.join("maa4linux"))
    }

    pub fn runtime_root(&self) -> PathBuf {
        self.data_root().join("runtime")
    }

    pub fn downloads_dir(&self) -> PathBuf {
        self.data_root().join("downloads")
    }

    pub fn create_runtime_directory(&self) -> PathBuf {
        let root = self.runtime_root();
        fs::create_dir_all(&root).expect("runtime dir");
        root
    }

    pub fn create_broken_runtime_with_library(&self) -> PathBuf {
        let root = self.create_runtime_directory();
        fs::create_dir_all(root.join("lib")).expect("lib dir");
        fs::write(root.join("lib").join("libMaaCore.so"), b"not a real ELF").expect("fake lib");
        root
    }

    pub fn hanging_adb(&self) -> PathBuf {
        let path = self.root().join("hang-adb");
        fs::write(&path, "#!/bin/sh\nsleep 15\n").expect("write hang-adb");
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).expect("chmod hang-adb");
        path
    }

    /// Write `runtime.root` from `MAA4LINUX_TEST_RUNTIME`.
    pub fn use_test_runtime(&self) -> bool {
        let Some(root) = std::env::var_os("MAA4LINUX_TEST_RUNTIME") else {
            return false;
        };
        self.write_config(&format!(
            r#"{{"runtime":{{"root":{}}}}}"#,
            serde_json::to_string(Path::new(&root)).expect("json path")
        ));
        true
    }

    /// A runtime that `runtime info` considers complete at the layout level.
    pub fn create_usable_runtime(&self, version: &str) -> PathBuf {
        let root = self.create_runtime_directory();
        fs::create_dir_all(root.join("lib")).expect("lib dir");
        fs::write(root.join("lib").join("libMaaCore.so"), b"old core").expect("lib");
        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks dir");
        fs::write(
            root.join(".installed.json"),
            format!(r#"{{"version":"{version}","source":"fixture","installed_at":"2026-12-10T16:00:00Z"}}"#),
        )
        .expect("metadata");
        root
    }
}

pub fn run(command: &mut Command) -> Output {
    command.output().expect("spawn maa4linux")
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}
