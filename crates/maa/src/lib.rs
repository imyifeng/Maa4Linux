//! Thin, UI-free wrapper around MaaCore.
//!
//! This crate only contains the FFI boundary: it loads `libMaaCore.so` at
//! runtime (through `maa-sys`) and exposes the parts of the core that the
//! client needs. It deliberately has no network, async-runtime or UI
//! dependencies so it can be reused by any frontend.

use std::ffi::CStr;
use std::fmt;
use std::path::{Path, PathBuf};

mod assistant;
pub mod events;
pub mod session;
pub mod task;

pub use events::{CoreEvent, EventKind};
pub use session::{
    CaptureError, ConnectFailure, ConnectRequest, ConnectState, CoreApi, CoreConfig, CoreFactory,
    DeviceInfo, RealCoreFactory, RunOutcome, RunStarted, Session, SessionEvent, TaskError,
};
pub use task::{FightParams, StartUpParams, TaskSpec, TaskSpecError, TaskType};

/// Name of the MaaCore shared library on Linux.
pub const CORE_LIB_NAME: &str = "libMaaCore.so";

/// Touch backend passed to `AsstSetInstanceOption`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TouchMode {
    #[default]
    Maatouch,
    Minitouch,
    Adb,
}

impl TouchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Maatouch => "maatouch",
            Self::Minitouch => "minitouch",
            Self::Adb => "adb",
        }
    }
}

impl fmt::Display for TouchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A loaded MaaCore instance.
///
/// MaaCore keeps process-global state (`maa-sys` stores the loaded library in
/// a static), so at most one `Core` should be alive at a time. Dropping it
/// unloads the library.
#[derive(Debug)]
pub struct Core {
    version: String,
    lib_path: PathBuf,
}

/// Reasons loading MaaCore can fail.
#[derive(Debug)]
pub enum CoreError {
    /// The shared library could not be opened or is missing required symbols.
    Load { path: PathBuf, message: String },
    /// `AsstGetVersion` returned a null pointer.
    VersionUnavailable,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load { path, message } => {
                write!(f, "failed to load {}: {message}", path.display())
            }
            Self::VersionUnavailable => write!(f, "MaaCore returned a null version"),
        }
    }
}

impl std::error::Error for CoreError {}

impl Core {
    /// Load MaaCore from an explicit shared-library path and read its version.
    pub fn load(lib_path: &Path) -> Result<Self, CoreError> {
        maa_sys::binding::load(lib_path).map_err(|source| CoreError::Load {
            path: lib_path.to_path_buf(),
            message: source.to_string(),
        })?;

        // SAFETY: the library was loaded above, so all symbols are available.
        let version = unsafe {
            let ptr = maa_sys::binding::AsstGetVersion();
            if ptr.is_null() {
                None
            } else {
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        };

        match version {
            Some(version) => Ok(Self {
                version,
                lib_path: lib_path.to_path_buf(),
            }),
            None => {
                maa_sys::binding::unload();
                Err(CoreError::VersionUnavailable)
            }
        }
    }

    /// Version reported by `AsstGetVersion`, for example `v6.23.3`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Path this instance was loaded from.
    pub fn lib_path(&self) -> &Path {
        &self.lib_path
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        maa_sys::binding::unload();
    }
}
