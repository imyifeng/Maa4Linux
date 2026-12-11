//! Pure UI logic: formatting and startup gates.
//!
//! Nothing here depends on GPUI, so it can be tested without opening a window.

use std::path::Path;
use std::time::Duration;

use maa4linux::runtime::{RuntimeError, RuntimeReport};

/// Human-readable duration for the connection-test line.
///
/// Sub-second values stay in milliseconds; longer values use seconds with
/// enough precision to see slow ADB handshakes without a wall of digits.
pub fn format_elapsed(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < 1_000 {
        format!("{millis} ms")
    } else if elapsed.as_secs() < 10 {
        format!("{:.2} s", elapsed.as_secs_f64())
    } else {
        format!("{:.1} s", elapsed.as_secs_f64())
    }
}

/// `1280×720`, or `None` when the core did not report a resolution.
pub fn resolution_text(resolution: Option<(u32, u32)>) -> Option<String> {
    resolution.map(|(width, height)| format!("{width}×{height}"))
}

/// What the blocking startup page should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeGate {
    Ready {
        version: String,
    },
    Blocked {
        path: String,
        reason: String,
        next_step: String,
    },
}

/// Turn a runtime inspection into either the main UI or the blocking page.
pub fn runtime_gate(
    runtime_root: &Path,
    result: Result<RuntimeReport, RuntimeError>,
) -> RuntimeGate {
    match result {
        Ok(report) => RuntimeGate::Ready {
            version: report.core_version,
        },
        Err(error) => RuntimeGate::Blocked {
            path: runtime_root.display().to_string(),
            reason: error.to_string(),
            next_step: error.next_step().to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn elapsed_uses_milliseconds_below_one_second() {
        assert_eq!(format_elapsed(Duration::ZERO), "0 ms");
        assert_eq!(format_elapsed(Duration::from_millis(850)), "850 ms");
        assert_eq!(format_elapsed(Duration::from_millis(999)), "999 ms");
    }

    #[test]
    fn elapsed_uses_seconds_from_one_second() {
        assert_eq!(format_elapsed(Duration::from_millis(1_234)), "1.23 s");
        assert_eq!(format_elapsed(Duration::from_millis(9_876)), "9.88 s");
        assert_eq!(format_elapsed(Duration::from_secs(12)), "12.0 s");
    }

    #[test]
    fn resolution_is_formatted_with_a_multiplication_sign() {
        assert_eq!(
            resolution_text(Some((1280, 720))).as_deref(),
            Some("1280×720")
        );
        assert_eq!(resolution_text(None), None);
    }

    #[test]
    fn a_complete_runtime_opens_the_main_ui() {
        let root = PathBuf::from("/opt/maa");
        let gate = runtime_gate(
            &root,
            Ok(RuntimeReport {
                runtime_root: root.clone(),
                lib_path: root.join("lib").join("libMaaCore.so"),
                core_version: "v6.23.3".to_owned(),
                installed_at: None,
            }),
        );
        assert_eq!(
            gate,
            RuntimeGate::Ready {
                version: "v6.23.3".to_owned()
            }
        );
    }

    #[test]
    fn a_missing_runtime_blocks_with_path_and_next_step() {
        let root = PathBuf::from("/opt/maa");
        let gate = runtime_gate(&root, Err(RuntimeError::MissingRoot { root: root.clone() }));
        let RuntimeGate::Blocked {
            path,
            reason,
            next_step,
        } = gate
        else {
            panic!("a missing runtime must block");
        };
        assert_eq!(path, "/opt/maa");
        assert!(reason.contains("does not exist"), "{reason}");
        assert!(next_step.contains("runtime install"), "{next_step}");
    }
}
