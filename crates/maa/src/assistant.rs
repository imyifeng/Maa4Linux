//! Safe ownership of one `AsstHandle`.
//!
//! The handle is created and destroyed on the session actor thread; this
//! module only wraps the FFI calls that take the handle so the rest of the
//! crate does not deal with raw pointers.

use std::ffi::{CString, c_void};

use maa_sys::binding::{self, AsstApiCallback, AsstHandle};

use crate::TouchMode;

/// `AsstInstanceOptionKey::TouchMode` (value 2 in the C ABI).
const TOUCH_MODE_KEY: i32 = 2;

/// `AsstInstanceOptionKey::KillAdbOnExit` (value 5 in the C ABI).
const KILL_ADB_ON_EXIT_KEY: i32 = 5;

/// Largest screenshot accepted by [`Assistant::image`].
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

pub(crate) struct Assistant {
    handle: AsstHandle,
}

impl Assistant {
    /// Create a handle whose callback receives every core message.
    pub(crate) fn create(callback: AsstApiCallback, userdata: *mut c_void) -> Result<Self, String> {
        // SAFETY: the callback and userdata stay alive until `Drop` calls
        // `AsstDestroy`; the caller guarantees that contract.
        let handle = unsafe { binding::AsstCreateEx(callback, userdata) };
        if handle.is_null() {
            Err("MaaCore returned a null assistant handle".to_owned())
        } else {
            Ok(Self { handle })
        }
    }

    pub(crate) fn set_touch_mode(&self, mode: TouchMode) -> Result<(), String> {
        self.set_instance_option(TOUCH_MODE_KEY, mode.as_str(), "TouchMode")
    }

    /// Ask MaaCore to kill the adb server when the assistant is destroyed.
    pub(crate) fn set_kill_adb_on_exit(&self, enabled: bool) -> Result<(), String> {
        let value = if enabled { "1" } else { "0" };
        self.set_instance_option(KILL_ADB_ON_EXIT_KEY, value, "KillAdbOnExit")
    }

    fn set_instance_option(&self, key: i32, value: &str, name: &str) -> Result<(), String> {
        let value = CString::new(value).expect("instance option values contain no NUL");
        // SAFETY: the handle is alive and `value` outlives the call.
        let ok = unsafe { binding::AsstSetInstanceOption(self.handle, key, value.as_ptr()) };
        if ok == 1 {
            Ok(())
        } else {
            Err(format!(
                "AsstSetInstanceOption({name}, {}) returned {ok}",
                value.to_string_lossy()
            ))
        }
    }

    /// Queue an asynchronous connection. Never blocks on the device.
    pub(crate) fn async_connect(
        &self,
        adb_path: &str,
        address: &str,
        config: &str,
    ) -> Result<i32, String> {
        let adb_path = CString::new(adb_path).map_err(|_| "adb path contains a NUL byte")?;
        let address = CString::new(address).map_err(|_| "address contains a NUL byte")?;
        let config =
            CString::new(config).map_err(|_| "connection config name contains a NUL byte")?;

        // SAFETY: the handle is alive and all strings outlive the call.
        let call_id = unsafe {
            binding::AsstAsyncConnect(
                self.handle,
                adb_path.as_ptr(),
                address.as_ptr(),
                config.as_ptr(),
                0,
            )
        };
        if call_id <= 0 {
            Err(format!("AsstAsyncConnect returned call id {call_id}"))
        } else {
            Ok(call_id)
        }
    }

    pub(crate) fn connected(&self) -> bool {
        // SAFETY: the handle is alive.
        unsafe { binding::AsstConnected(self.handle) != 0 }
    }

    /// Queue one task and return its id; `0` means the core rejected it.
    pub(crate) fn append_task(&self, task_type: &str, params: &str) -> Result<i32, String> {
        let task_type_c = CString::new(task_type).map_err(|_| "task type contains a NUL byte")?;
        let params_c = CString::new(params).map_err(|_| "task params contain a NUL byte")?;

        // SAFETY: the handle is alive and both strings outlive the call.
        let task_id = unsafe {
            binding::AsstAppendTask(self.handle, task_type_c.as_ptr(), params_c.as_ptr())
        };
        if task_id <= 0 {
            Err(format!(
                "AsstAppendTask({task_type}, {params}) returned {task_id}"
            ))
        } else {
            Ok(task_id)
        }
    }

    pub(crate) fn start(&self) -> Result<(), String> {
        // SAFETY: the handle is alive.
        let ok = unsafe { binding::AsstStart(self.handle) };
        if ok == 1 {
            Ok(())
        } else {
            Err(format!("AsstStart returned {ok}"))
        }
    }

    pub(crate) fn stop(&self) -> Result<(), String> {
        // SAFETY: the handle is alive.
        let ok = unsafe { binding::AsstStop(self.handle) };
        if ok == 1 {
            Ok(())
        } else {
            Err(format!("AsstStop returned {ok}"))
        }
    }

    /// Latest screenshot as PNG, or `None` when the cache is still empty.
    pub(crate) fn image(&self) -> Result<Option<Vec<u8>>, String> {
        let mut size = 4 * 1024 * 1024;

        loop {
            let mut buffer = vec![0u8; size];
            // SAFETY: the handle is alive and `buffer` has `size` writable bytes.
            let written = unsafe {
                binding::AsstGetImage(
                    self.handle,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    size as u64,
                )
            };

            if written == u64::MAX {
                if size >= MAX_IMAGE_BYTES {
                    return Err(format!(
                        "screenshot does not fit in {MAX_IMAGE_BYTES} bytes"
                    ));
                }
                size *= 2;
                continue;
            }
            if written == 0 {
                return Ok(None);
            }

            buffer.truncate(written as usize);
            return Ok(Some(buffer));
        }
    }
}

impl Drop for Assistant {
    fn drop(&mut self) {
        // SAFETY: the handle was created by `AsstCreateEx` and is dropped once.
        unsafe { binding::AsstDestroy(self.handle) };
    }
}
