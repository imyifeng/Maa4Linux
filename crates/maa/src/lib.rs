//! Thin, UI-free wrapper around MaaCore.
//!
//! This crate only contains the FFI boundary: it loads `libMaaCore.so` at
//! runtime (through `maa-sys`) and exposes the parts of the core that the
//! client needs. It deliberately has no network, async-runtime or UI
//! dependencies so it can be reused by any frontend.

use std::ffi::CStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod assistant;
pub mod events;
pub mod session;
pub mod task;

pub use events::{CoreEvent, EventKind};
pub use session::{
    CaptureError, ConnectFailure, ConnectRequest, ConnectState, CoreApi, CoreConfig, CoreFactory,
    DeviceInfo, RealCoreFactory, RunOutcome, RunStarted, Session, SessionEvent, TaskError,
};
pub use task::{
    AwardParams, CLIENT_TYPES, DEFAULT_FACILITY_ORDER, DroneUse, FightParams, InfrastMode,
    InfrastParams, MallParams, RecruitParams, StartUpParams, TaskSpec, TaskSpecError, TaskType,
};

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
/// a static) and creates process-global worker pools (OpenCV/ONNX) that are
/// not safe to destroy and recreate. The library therefore stays mapped for
/// the lifetime of the process; dropping this guard only forgets the path and
/// version. A second load of a different library is rejected.
#[derive(Debug)]
pub struct Core {
    version: String,
    lib_path: PathBuf,
}

struct LoadedLibrary {
    path: PathBuf,
    version: String,
}

/// Serialises `dlopen` and records which library is mapped for the process.
static LOAD_LOCK: Mutex<()> = Mutex::new(());
static LOADED: Mutex<Option<LoadedLibrary>> = Mutex::new(None);

/// Reasons loading MaaCore can fail.
#[derive(Debug)]
pub enum CoreError {
    /// The shared library could not be opened or is missing required symbols.
    Load { path: PathBuf, message: String },
    /// A library is already mapped; a process can only use one MaaCore.
    AlreadyLoaded { path: PathBuf },
    /// `AsstGetVersion` returned a null pointer.
    VersionUnavailable,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load { path, message } => {
                write!(f, "failed to load {}: {message}", path.display())
            }
            Self::AlreadyLoaded { path } => write!(
                f,
                "MaaCore is already loaded from {}; a process can only use one core library",
                path.display()
            ),
            Self::VersionUnavailable => write!(f, "MaaCore returned a null version"),
        }
    }
}

impl std::error::Error for CoreError {}

impl Core {
    /// Load MaaCore from an explicit shared-library path and read its version.
    ///
    /// Loading the same path again returns a new guard without re-opening the
    /// library, so a long-lived process can start several sessions.
    pub fn load(lib_path: &Path) -> Result<Self, CoreError> {
        let _guard = LOAD_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(loaded) = LOADED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            if loaded.path == lib_path {
                return Ok(Self {
                    version: loaded.version.clone(),
                    lib_path: loaded.path.clone(),
                });
            }
            return Err(CoreError::AlreadyLoaded {
                path: loaded.path.clone(),
            });
        }

        if maa_sys::binding::loaded() {
            return Err(CoreError::AlreadyLoaded {
                path: lib_path.to_path_buf(),
            });
        }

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
            Some(version) => {
                *LOADED
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(LoadedLibrary {
                    path: lib_path.to_path_buf(),
                    version: version.clone(),
                });
                Ok(Self {
                    version,
                    lib_path: lib_path.to_path_buf(),
                })
            }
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
        // Deliberately keep the library mapped. See the type-level comment:
        // MaaCore's worker pools outlive an assistant and unloading the
        // library between sessions leaks their threads (observed as ~15
        // `maa-core-actor`-named threads per OpenCV pool). The process exit
        // releases the mapping.
    }
}
