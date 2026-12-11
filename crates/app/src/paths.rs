//! XDG paths and runtime directory layout.
//!
//! Resolution order for the runtime root:
//!
//! 1. `MAA4LINUX_RUNTIME_ROOT` (environment overrides the config file)
//! 2. `runtime.root` from `config.json`
//! 3. `$MAA4LINUX_DATA_DIR/runtime`, falling back to `$MAA4LINUX_DATA_DIR`
//!    itself when it already looks like an unpacked MAA package
//! 4. `$XDG_DATA_HOME/maa4linux/runtime`

use std::path::{Path, PathBuf};

use maa::CORE_LIB_NAME;

use crate::config::Config;

/// Environment variables that influence path resolution.
///
/// Kept as a plain struct so tests can exercise defaults and precedence
/// without mutating the process environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub config_home: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub runtime_root: Option<PathBuf>,
    /// Overrides the release index used by `runtime install` (tests, mirrors).
    pub release_api: Option<String>,
}

impl Env {
    pub fn from_process() -> Self {
        // The XDG spec says relative paths must be ignored.
        let xdg = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };

        Self {
            config_home: xdg("XDG_CONFIG_HOME"),
            data_home: xdg("XDG_DATA_HOME"),
            home: std::env::var_os("HOME").map(PathBuf::from),
            data_dir: std::env::var_os("MAA4LINUX_DATA_DIR").map(PathBuf::from),
            runtime_root: std::env::var_os("MAA4LINUX_RUNTIME_ROOT").map(PathBuf::from),
            release_api: std::env::var("MAA4LINUX_RELEASE_API")
                .ok()
                .filter(|value| !value.trim().is_empty()),
        }
    }

    /// `~/.config/maa4linux/config.json` unless `XDG_CONFIG_HOME` is set.
    pub fn config_path(&self) -> Result<PathBuf, PathError> {
        Ok(self.config_base()?.join("maa4linux").join("config.json"))
    }

    /// `$XDG_CONFIG_HOME`, or `~/.config` when the variable is unset.
    pub fn config_base(&self) -> Result<PathBuf, PathError> {
        self.config_home
            .clone()
            .or_else(|| self.home.as_ref().map(|home| home.join(".config")))
            .ok_or(PathError::MissingBase {
                what: "XDG_CONFIG_HOME or HOME",
            })
    }

    /// Data root holding `runtime/`, `user/` and `downloads/`.
    pub fn data_root(&self) -> Result<PathBuf, PathError> {
        if let Some(directory) = &self.data_dir {
            return absolute(directory);
        }

        let base = self
            .data_home
            .clone()
            .or_else(|| {
                self.home
                    .as_ref()
                    .map(|home| home.join(".local").join("share"))
            })
            .ok_or(PathError::MissingBase {
                what: "XDG_DATA_HOME or HOME",
            })?;
        Ok(base.join("maa4linux"))
    }
}

/// Absolute paths derived from the config and environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeLayout {
    pub config_path: PathBuf,
    pub data_root: PathBuf,
    pub runtime_root: PathBuf,
}

impl RuntimeLayout {
    pub fn resolve(config: &Config, env: &Env) -> Result<Self, PathError> {
        let config_path = env.config_path()?;
        let data_root = env.data_root()?;

        let runtime_root = match env.runtime_root.as_ref().or(config.runtime.root.as_ref()) {
            Some(configured) => {
                let expanded = expand_tilde(configured, env.home.as_deref());
                if expanded.is_absolute() {
                    expanded
                } else {
                    data_root.join(expanded)
                }
            }
            None => default_runtime_root(&data_root),
        };

        Ok(Self {
            config_path,
            data_root,
            runtime_root,
        })
    }

    /// Directory passed to `AsstSetUserDir`.
    pub fn user_dir(&self) -> PathBuf {
        self.data_root.join("user")
    }

    /// Directory for `.part` downloads and the verified package cache.
    pub fn downloads_dir(&self) -> PathBuf {
        self.data_root.join("downloads")
    }

    /// `<runtime>/lib/libMaaCore.so` first (the layout our installer
    /// creates), then the flat `<runtime>/libMaaCore.so` used by the
    /// official Linux package.
    pub fn core_lib_candidates(&self) -> Vec<PathBuf> {
        core_lib_candidates_in(&self.runtime_root)
    }

    pub fn core_lib(&self) -> Option<PathBuf> {
        core_lib_in(&self.runtime_root)
    }

    /// `<runtime>/resource` first, then a distro-style
    /// `<runtime>/share/maa/resource`.
    #[allow(dead_code)]
    pub fn resource_candidates(&self) -> Vec<PathBuf> {
        resource_candidates_in(&self.runtime_root)
    }

    pub fn resource_root(&self) -> Option<PathBuf> {
        resource_root_in(&self.runtime_root)
    }

    /// `.installed.json` written by `runtime install`.
    pub fn installed_metadata(&self) -> PathBuf {
        self.runtime_root.join(".installed.json")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("cannot determine {what}; set it in the environment")]
    MissingBase { what: &'static str },
    #[error("cannot resolve `{path}`: {source}", path = .path.display())]
    Absolute {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Candidate library paths under any runtime root.
pub fn core_lib_candidates_in(root: &Path) -> Vec<PathBuf> {
    vec![
        root.join("lib").join(CORE_LIB_NAME),
        root.join(CORE_LIB_NAME),
    ]
}

/// The core library inside `root`, if present.
pub fn core_lib_in(root: &Path) -> Option<PathBuf> {
    core_lib_candidates_in(root)
        .into_iter()
        .find(|candidate| candidate.is_file())
}

/// Candidate resource directories under any runtime root.
pub fn resource_candidates_in(root: &Path) -> Vec<PathBuf> {
    vec![
        root.join("resource"),
        root.join("share").join("maa").join("resource"),
    ]
}

/// The resource directory inside `root`, if it has a `tasks/` directory.
pub fn resource_root_in(root: &Path) -> Option<PathBuf> {
    resource_candidates_in(root)
        .into_iter()
        .find(|candidate| candidate.join("tasks").is_dir())
}

fn absolute(path: &Path) -> Result<PathBuf, PathError> {
    std::path::absolute(path).map_err(|source| PathError::Absolute {
        path: path.to_path_buf(),
        source,
    })
}

fn expand_tilde(path: &Path, home: Option<&Path>) -> PathBuf {
    let Some(home) = home else {
        return path.to_path_buf();
    };
    let raw = path.to_string_lossy();

    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    path.to_path_buf()
}

fn default_runtime_root(data_root: &Path) -> PathBuf {
    let nested = data_root.join("runtime");
    if nested.is_dir() {
        return nested;
    }
    // Allow `MAA4LINUX_DATA_DIR` to point straight at an unpacked MAA
    // package (useful for a user-managed installation).
    if is_runtime_root(data_root) {
        return data_root.to_path_buf();
    }
    nested
}

fn is_runtime_root(root: &Path) -> bool {
    root.join("lib").join(CORE_LIB_NAME).is_file() || root.join(CORE_LIB_NAME).is_file()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn env_under(base: &Path) -> Env {
        Env {
            config_home: Some(base.join("config")),
            data_home: Some(base.join("data")),
            home: Some(base.join("home")),
            data_dir: None,
            runtime_root: None,
            release_api: None,
        }
    }

    #[test]
    fn defaults_follow_the_xdg_layout() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let layout = RuntimeLayout::resolve(&Config::default(), &env_under(base)).expect("resolve");

        assert_eq!(
            layout.config_path,
            base.join("config").join("maa4linux").join("config.json")
        );
        assert_eq!(layout.data_root, base.join("data").join("maa4linux"));
        assert_eq!(
            layout.runtime_root,
            base.join("data").join("maa4linux").join("runtime")
        );
        assert_eq!(
            layout.user_dir(),
            base.join("data").join("maa4linux").join("user")
        );
        assert_eq!(
            layout.downloads_dir(),
            base.join("data").join("maa4linux").join("downloads")
        );
    }

    #[test]
    fn data_dir_environment_variable_overrides_xdg_data_home() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let override_dir = base.join("override");
        let mut env = env_under(base);
        env.data_dir = Some(override_dir.clone());

        let layout = RuntimeLayout::resolve(&Config::default(), &env).expect("resolve");
        assert_eq!(layout.data_root, override_dir);
        assert_eq!(layout.runtime_root, override_dir.join("runtime"));
    }

    #[test]
    fn config_file_runtime_root_is_used() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let mut config = Config::default();
        config.runtime.root = Some(base.join("existing-maa"));

        let layout = RuntimeLayout::resolve(&config, &env_under(base)).expect("resolve");
        assert_eq!(layout.runtime_root, base.join("existing-maa"));
    }

    #[test]
    fn environment_runtime_root_overrides_the_config_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let mut config = Config::default();
        config.runtime.root = Some(base.join("from-config"));
        let mut env = env_under(base);
        env.runtime_root = Some(base.join("from-env"));

        let layout = RuntimeLayout::resolve(&config, &env).expect("resolve");
        assert_eq!(layout.runtime_root, base.join("from-env"));
    }

    #[test]
    fn relative_runtime_root_is_resolved_under_the_data_root() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let mut config = Config::default();
        config.runtime.root = Some(PathBuf::from("portable-runtime"));

        let layout = RuntimeLayout::resolve(&config, &env_under(base)).expect("resolve");
        assert_eq!(
            layout.runtime_root,
            base.join("data").join("maa4linux").join("portable-runtime")
        );
    }

    #[test]
    fn tilde_in_runtime_root_expands_to_home() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let mut config = Config::default();
        config.runtime.root = Some(PathBuf::from("~/maa"));

        let layout = RuntimeLayout::resolve(&config, &env_under(base)).expect("resolve");
        assert_eq!(layout.runtime_root, base.join("home").join("maa"));
    }

    #[test]
    fn data_dir_pointing_at_an_unpacked_package_is_used_directly() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let package = base.join("package");
        fs::create_dir_all(&package).expect("create package");
        fs::write(package.join("libMaaCore.so"), b"fake").expect("write lib");

        let mut env = env_under(base);
        env.data_dir = Some(package.clone());
        let layout = RuntimeLayout::resolve(&Config::default(), &env).expect("resolve");
        assert_eq!(layout.runtime_root, package);
    }

    #[test]
    fn nested_runtime_directory_wins_over_a_package_at_the_data_root() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let data = base.join("data-dir");
        fs::create_dir_all(data.join("runtime")).expect("runtime dir");
        fs::write(data.join("libMaaCore.so"), b"flat").expect("flat lib");
        fs::write(data.join("runtime").join("libMaaCore.so"), b"nested").expect("nested lib");

        let mut env = env_under(base);
        env.data_dir = Some(data.clone());
        let layout = RuntimeLayout::resolve(&Config::default(), &env).expect("resolve");
        assert_eq!(layout.runtime_root, data.join("runtime"));
    }

    #[test]
    fn library_candidates_prefer_the_ticket_layout() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        fs::create_dir_all(root.join("lib")).expect("lib dir");
        fs::write(root.join("lib").join(CORE_LIB_NAME), b"ticket").expect("ticket lib");
        fs::write(root.join(CORE_LIB_NAME), b"flat").expect("flat lib");

        let layout = RuntimeLayout {
            config_path: root.join("config.json"),
            data_root: root.to_path_buf(),
            runtime_root: root.to_path_buf(),
        };

        assert_eq!(
            layout.core_lib(),
            Some(root.join("lib").join(CORE_LIB_NAME))
        );
        assert_eq!(
            layout.core_lib_candidates(),
            vec![
                root.join("lib").join(CORE_LIB_NAME),
                root.join(CORE_LIB_NAME)
            ]
        );
    }

    #[test]
    fn resource_root_requires_the_tasks_directory() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        fs::create_dir_all(root.join("resource")).expect("resource dir");

        let layout = RuntimeLayout {
            config_path: root.join("config.json"),
            data_root: root.to_path_buf(),
            runtime_root: root.to_path_buf(),
        };
        assert_eq!(layout.resource_root(), None);

        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks dir");
        assert_eq!(layout.resource_root(), Some(root.join("resource")));
    }

    #[test]
    fn flat_official_package_layout_is_supported() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        fs::write(root.join(CORE_LIB_NAME), b"flat").expect("flat lib");
        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks dir");

        let layout = RuntimeLayout {
            config_path: root.join("config.json"),
            data_root: root.to_path_buf(),
            runtime_root: root.to_path_buf(),
        };
        assert_eq!(layout.core_lib(), Some(root.join(CORE_LIB_NAME)));
        assert_eq!(layout.resource_root(), Some(root.join("resource")));
    }
}
