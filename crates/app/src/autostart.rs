//! Login autostart entry (`$XDG_CONFIG_HOME/autostart/maa4linux.desktop`).
//!
//! The GUI is the only writer of this file. Enabling it always rewrites the
//! entry with the current executable's absolute path; disabling removes only
//! our own file and leaves other applications' entries alone.

use std::io;
use std::path::{Path, PathBuf};

use crate::paths::{Env, PathError};

/// Name of the autostart entry; matches the packaged desktop file.
pub const DESKTOP_FILE_NAME: &str = "maa4linux.desktop";

/// `$XDG_CONFIG_HOME/autostart/maa4linux.desktop` (or `~/.config/...`).
pub fn path_for(env: &Env) -> Result<PathBuf, PathError> {
    Ok(desktop_file(&env.config_base()?))
}

/// Entry path below a config base such as `$XDG_CONFIG_HOME`.
pub fn desktop_file(config_base: &Path) -> PathBuf {
    config_base.join("autostart").join(DESKTOP_FILE_NAME)
}

/// Whether login autostart is currently enabled.
pub fn is_enabled(path: &Path) -> bool {
    path.is_file()
}

/// Write the entry for `executable`, creating the autostart directory.
pub fn enable(path: &Path, executable: &Path) -> io::Result<()> {
    let entry = render(executable)?;
    write_atomic(path, entry.as_bytes())
}

/// Remove the entry. Missing files are treated as already disabled.
pub fn disable(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Full desktop entry text. `Exec` always names the executable absolutely so
/// autostart works no matter what `PATH` the session starts with.
fn render(executable: &Path) -> io::Result<String> {
    let executable = executable.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the executable path is not valid UTF-8",
        )
    })?;
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.5\n\
         Name=Maa4Linux\n\
         GenericName=Arknights Assistant\n\
         Comment=Linux desktop client for MaaAssistantArknights\n\
         Exec={}\n\
         Icon=maa4linux\n\
         Terminal=false\n\
         Categories=Utility;Game;\n\
         StartupNotify=true\n\
         StartupWMClass=maa4linux\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_argument(executable)
    ))
}

/// Quote an `Exec` argument per the Desktop Entry spec. Quoting is always
/// safe and required for paths containing spaces.
fn exec_argument(raw: &str) -> String {
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for character in raw.chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// Write through a sibling temporary file so an interrupted enable never
/// leaves a truncated entry behind.
fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the entry has no parent"))?;
    std::fs::create_dir_all(parent)?;

    let temporary = parent.join(format!(".{DESKTOP_FILE_NAME}.{}.tmp", std::process::id()));
    let result =
        std::fs::write(&temporary, contents).and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::paths::Env;

    fn env_under(base: &Path) -> Env {
        Env {
            config_home: Some(base.join("config")),
            home: Some(base.join("home")),
            ..Env::default()
        }
    }

    fn autostart_dir(base: &Path) -> PathBuf {
        base.join("config").join("autostart")
    }

    fn executable(base: &Path) -> PathBuf {
        base.join("bin").join("maa4linux-gui")
    }

    #[test]
    fn entry_lives_under_xdg_config_home() {
        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path();
        assert_eq!(
            path_for(&env_under(base)).expect("path"),
            autostart_dir(base).join(DESKTOP_FILE_NAME)
        );
    }

    #[test]
    fn entry_falls_back_to_home_dot_config() {
        let temp = tempfile::tempdir().expect("tempdir");
        let base = temp.path();
        let env = Env {
            config_home: None,
            home: Some(base.join("home")),
            ..Env::default()
        };
        assert_eq!(
            path_for(&env).expect("path"),
            base.join("home")
                .join(".config")
                .join("autostart")
                .join(DESKTOP_FILE_NAME)
        );
    }

    #[test]
    fn entry_needs_a_config_base() {
        let error = path_for(&Env::default()).expect_err("no HOME or XDG_CONFIG_HOME");
        assert!(error.to_string().contains("XDG_CONFIG_HOME"), "{error}");
    }

    #[test]
    fn enable_writes_a_desktop_entry_for_the_executable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        let executable = executable(temp.path());

        enable(&path, &executable).expect("enable");

        assert!(is_enabled(&path));
        let entry = fs::read_to_string(&path).expect("read entry");
        assert!(entry.starts_with("[Desktop Entry]\n"), "{entry}");
        assert!(entry.contains("Type=Application\n"), "{entry}");
        assert!(
            entry.contains(&format!("Exec=\"{}\"\n", executable.display())),
            "{entry}"
        );
        assert!(entry.contains("Icon=maa4linux\n"), "{entry}");
        assert!(entry.contains("Terminal=false\n"), "{entry}");
        assert!(entry.contains("StartupWMClass=maa4linux\n"), "{entry}");
        assert!(
            entry.contains("X-GNOME-Autostart-enabled=true\n"),
            "{entry}"
        );
    }

    #[test]
    fn enabling_twice_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        let executable = executable(temp.path());

        enable(&path, &executable).expect("first enable");
        let first = fs::read_to_string(&path).expect("read");
        enable(&path, &executable).expect("second enable");
        let second = fs::read_to_string(&path).expect("read");

        assert_eq!(first, second);
        let entries: Vec<_> = fs::read_dir(path.parent().expect("parent"))
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from(DESKTOP_FILE_NAME)]);
    }

    #[test]
    fn enabling_again_updates_a_stale_executable_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");

        enable(&path, &temp.path().join("old").join("maa4linux-gui")).expect("first");
        enable(&path, &temp.path().join("new").join("maa4linux-gui")).expect("second");

        let entry = fs::read_to_string(&path).expect("read");
        assert!(!entry.contains("/old/"), "{entry}");
        assert!(entry.contains("/new/maa4linux-gui"), "{entry}");
    }

    #[test]
    fn executable_path_with_spaces_is_quoted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        let executable = temp.path().join("Maa 4").join("maa4linux gui");

        enable(&path, &executable).expect("enable");

        let entry = fs::read_to_string(&path).expect("read");
        assert!(
            entry.contains(&format!("Exec=\"{}\"\n", executable.display())),
            "{entry}"
        );
    }

    #[test]
    fn quotes_and_backslashes_in_the_path_are_escaped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        let executable = temp.path().join("Maa \"4\"").join("bin\\maa4linux-gui");

        enable(&path, &executable).expect("enable");

        let entry = fs::read_to_string(&path).expect("read");
        assert!(
            entry.contains("Maa \\\"4\\\"") && entry.contains("bin\\\\maa4linux-gui"),
            "{entry}"
        );
    }

    #[test]
    fn disable_removes_the_entry_and_is_idempotent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        enable(&path, &executable(temp.path())).expect("enable");
        assert!(is_enabled(&path));

        disable(&path).expect("disable");
        assert!(!path.exists());
        disable(&path).expect("disable again");
    }

    #[test]
    fn disable_leaves_other_autostart_entries_alone() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = path_for(&env_under(temp.path())).expect("path");
        let other = path.with_file_name("someone-else.desktop");
        fs::create_dir_all(other.parent().expect("parent")).expect("create dir");
        fs::write(&other, b"[Desktop Entry]\n").expect("write other");

        enable(&path, &executable(temp.path())).expect("enable");
        disable(&path).expect("disable");

        assert!(other.exists());
    }
}
