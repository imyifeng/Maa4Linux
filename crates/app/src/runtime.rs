//! `runtime info`: verify a runtime directory and read MaaCore's version.

pub mod install;

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::paths::RuntimeLayout;

/// Loads a core library and returns its version.
///
/// This is the seam tests use to avoid needing a real 147 MB shared library.
pub trait CoreLoader {
    fn load_version(&self, lib: &Path) -> Result<String, String>;
}

/// Production loader backed by [`maa::Core`].
pub struct RealCoreLoader;

impl CoreLoader for RealCoreLoader {
    fn load_version(&self, lib: &Path) -> Result<String, String> {
        let core = maa::Core::load(lib).map_err(|error| error.to_string())?;
        Ok(core.version().to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeReport {
    pub runtime_root: PathBuf,
    pub lib_path: PathBuf,
    pub core_version: String,
    pub installed_at: Option<String>,
}

pub fn inspect(
    layout: &RuntimeLayout,
    loader: &dyn CoreLoader,
) -> Result<RuntimeReport, RuntimeError> {
    if !layout.runtime_root.is_dir() {
        return Err(RuntimeError::MissingRoot {
            root: layout.runtime_root.clone(),
        });
    }

    let lib_path = layout
        .core_lib()
        .ok_or_else(|| RuntimeError::MissingLibrary {
            root: layout.runtime_root.clone(),
            looked_for: join_paths(&layout.core_lib_candidates()),
        })?;

    if layout.resource_root().is_none() {
        return Err(RuntimeError::MissingResource {
            root: layout.runtime_root.clone(),
        });
    }

    let core_version = loader
        .load_version(&lib_path)
        .map_err(|reason| RuntimeError::Load {
            lib: lib_path.clone(),
            reason,
        })?;

    let installed_at = read_installed_at(&layout.installed_metadata());

    Ok(RuntimeReport {
        runtime_root: layout.runtime_root.clone(),
        lib_path,
        core_version,
        installed_at,
    })
}

/// One JSON object (JSON Lines friendly).
pub fn json(report: &RuntimeReport) -> String {
    serde_json::json!({
        "runtime_root": report.runtime_root,
        "core_version": report.core_version,
        "installed_at": report.installed_at,
        "lib_path": report.lib_path,
    })
    .to_string()
}

pub fn human(report: &RuntimeReport) -> String {
    format!(
        "runtime:      {}\ncore:         {}\ninstalled_at: {}\nlibrary:      {}\n",
        report.runtime_root.display(),
        report.core_version,
        report.installed_at.as_deref().unwrap_or("unknown"),
        report.lib_path.display(),
    )
}

fn read_installed_at(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("installed_at")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("runtime directory does not exist: {}", .root.display())]
    MissingRoot { root: PathBuf },

    #[error(
        "runtime at {} is incomplete: missing {CORE_LIB}; looked for {looked_for}",
        .root.display(),
        CORE_LIB = maa::CORE_LIB_NAME
    )]
    MissingLibrary { root: PathBuf, looked_for: String },

    #[error("runtime at {} is incomplete: missing resource/tasks", .root.display())]
    MissingResource { root: PathBuf },

    #[error("failed to load MaaCore from {}: {reason}", .lib.display())]
    Load { lib: PathBuf, reason: String },
}

impl RuntimeError {
    pub fn next_step(&self) -> &'static str {
        match self {
            Self::Load { .. } => {
                "run `maa4linux runtime install --force` to replace the runtime, then retry"
            }
            Self::MissingRoot { .. }
            | Self::MissingLibrary { .. }
            | Self::MissingResource { .. } => {
                "run `maa4linux runtime install` to install the runtime, or set `runtime.root` in the config file to an existing MAA directory"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use super::*;

    struct FakeCore {
        version: String,
        calls: RefCell<Vec<PathBuf>>,
    }

    impl FakeCore {
        fn new(version: &str) -> Self {
            Self {
                version: version.to_owned(),
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CoreLoader for FakeCore {
        fn load_version(&self, lib: &Path) -> Result<String, String> {
            self.calls.borrow_mut().push(lib.to_path_buf());
            Ok(self.version.clone())
        }
    }

    fn layout_at(root: &Path) -> RuntimeLayout {
        RuntimeLayout {
            config_path: root.join("config.json"),
            data_root: root.join("data"),
            runtime_root: root.to_path_buf(),
        }
    }

    fn prepare_runtime(root: &Path, ticket_layout: bool) {
        let lib_dir = if ticket_layout {
            root.join("lib")
        } else {
            root.to_path_buf()
        };
        fs::create_dir_all(&lib_dir).expect("lib dir");
        fs::write(lib_dir.join(maa::CORE_LIB_NAME), b"not a real library").expect("lib");
        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks");
    }

    #[test]
    fn success_reports_root_version_and_loaded_library() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        prepare_runtime(root, true);
        let loader = FakeCore::new("v6.23.3");

        let report = inspect(&layout_at(root), &loader).expect("inspect");
        assert_eq!(report.runtime_root, root);
        assert_eq!(report.core_version, "v6.23.3");
        assert_eq!(report.lib_path, root.join("lib").join(maa::CORE_LIB_NAME));
        assert_eq!(*loader.calls.borrow(), vec![report.lib_path.clone()]);
    }

    #[test]
    fn flat_package_layout_loads_the_flat_library() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        prepare_runtime(root, false);
        let loader = FakeCore::new("v6.23.3");

        let report = inspect(&layout_at(root), &loader).expect("inspect");
        assert_eq!(report.lib_path, root.join(maa::CORE_LIB_NAME));
    }

    #[test]
    fn missing_runtime_directory_is_reported() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("absent");
        let loader = FakeCore::new("v6.23.3");

        let error = inspect(&layout_at(&root), &loader).expect_err("must fail");
        assert!(matches!(error, RuntimeError::MissingRoot { .. }));
        assert!(error.to_string().contains("does not exist"));
        assert!(loader.calls.borrow().is_empty());
    }

    #[test]
    fn missing_library_is_reported_before_loading() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks");
        let loader = FakeCore::new("v6.23.3");

        let error = inspect(&layout_at(root), &loader).expect_err("must fail");
        let message = error.to_string();
        assert!(matches!(error, RuntimeError::MissingLibrary { .. }));
        assert!(message.contains("libMaaCore.so"), "{message}");
        assert!(loader.calls.borrow().is_empty());
        assert!(error.next_step().contains("maa4linux runtime install"));
    }

    #[test]
    fn missing_resource_tasks_is_reported_before_loading() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        fs::create_dir_all(root.join("lib")).expect("lib dir");
        fs::write(root.join("lib").join(maa::CORE_LIB_NAME), b"fake").expect("lib");
        let loader = FakeCore::new("v6.23.3");

        let error = inspect(&layout_at(root), &loader).expect_err("must fail");
        assert!(matches!(error, RuntimeError::MissingResource { .. }));
        assert!(error.to_string().contains("resource/tasks"));
        assert!(loader.calls.borrow().is_empty());
    }

    #[test]
    fn loader_failure_is_wrapped_with_the_path() {
        struct Failing;
        impl CoreLoader for Failing {
            fn load_version(&self, _lib: &Path) -> Result<String, String> {
                Err("bad ELF".to_owned())
            }
        }

        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        prepare_runtime(root, true);

        let error = inspect(&layout_at(root), &Failing).expect_err("must fail");
        let message = error.to_string();
        assert!(message.contains("bad ELF"), "{message}");
        assert!(message.contains("libMaaCore.so"), "{message}");
        assert!(error.next_step().contains("--force"));
    }

    #[test]
    fn installed_at_comes_from_the_install_metadata() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        prepare_runtime(root, true);
        fs::write(
            root.join(".installed.json"),
            r#"{"version":"v6.23.3","source":"file:///tmp/maa.tar.gz","installed_at":"2026-12-10T16:00:00Z"}"#,
        )
        .expect("metadata");

        let report = inspect(&layout_at(root), &FakeCore::new("v6.23.3")).expect("inspect");
        assert_eq!(report.installed_at.as_deref(), Some("2026-12-10T16:00:00Z"));
    }

    #[test]
    fn missing_or_broken_metadata_yields_unknown_installed_at() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        prepare_runtime(root, true);

        let report = inspect(&layout_at(root), &FakeCore::new("v6.23.3")).expect("inspect");
        assert_eq!(report.installed_at, None);

        fs::write(root.join(".installed.json"), "{broken").expect("metadata");
        let report = inspect(&layout_at(root), &FakeCore::new("v6.23.3")).expect("inspect");
        assert_eq!(report.installed_at, None);
    }

    #[test]
    fn json_is_a_single_object_with_the_required_fields() {
        let report = RuntimeReport {
            runtime_root: PathBuf::from("/opt/maa"),
            lib_path: PathBuf::from("/opt/maa/lib/libMaaCore.so"),
            core_version: "v6.23.3".to_owned(),
            installed_at: Some("2026-12-10T16:00:00Z".to_owned()),
        };

        let text = json(&report);
        assert!(!text.contains('\n'));
        let value: Value = serde_json::from_str(&text).expect("valid json");

        assert_eq!(value["runtime_root"], "/opt/maa");
        assert_eq!(value["core_version"], "v6.23.3");
        assert_eq!(value["installed_at"], "2026-12-10T16:00:00Z");
        assert_eq!(value["lib_path"], "/opt/maa/lib/libMaaCore.so");
    }

    #[test]
    fn json_keeps_installed_at_when_it_is_unknown() {
        let report = RuntimeReport {
            runtime_root: PathBuf::from("/opt/maa"),
            lib_path: PathBuf::from("/opt/maa/lib/libMaaCore.so"),
            core_version: "v6.23.3".to_owned(),
            installed_at: None,
        };

        let value: Value = serde_json::from_str(&json(&report)).expect("valid json");
        assert!(value.get("installed_at").is_some());
        assert!(value["installed_at"].is_null());
    }

    #[test]
    fn human_output_contains_the_path_and_version() {
        let report = RuntimeReport {
            runtime_root: PathBuf::from("/opt/maa"),
            lib_path: PathBuf::from("/opt/maa/lib/libMaaCore.so"),
            core_version: "v6.23.3".to_owned(),
            installed_at: None,
        };

        let text = human(&report);
        assert!(text.contains("/opt/maa"), "{text}");
        assert!(text.contains("v6.23.3"), "{text}");
        assert!(text.contains("unknown"), "{text}");
    }
}
