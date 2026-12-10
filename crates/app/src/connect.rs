//! `maa4linux connect`: drive the core actor through one connection.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use maa::{CaptureError, Session};

use crate::AppError;
use crate::cli::ConnectArgs;
use crate::config::Config;
use crate::events::{self, FollowOutcome, Printer};
use crate::launch::{self, Started};
use crate::paths::{Env, RuntimeLayout};
use crate::signals;

/// How often a blocking wait wakes up to notice Ctrl-C / SIGTERM.
const TICK: Duration = Duration::from_millis(100);

/// Extra time the CLI waits for a capture reply beyond the actor's own timeout.
const CAPTURE_REPLY_TIMEOUT: Duration = Duration::from_secs(20);

pub fn run(args: ConnectArgs) -> Result<u8, AppError> {
    signals::install();

    let env = Env::from_process();
    let config_path = env.config_path()?;
    let config = Config::load(&config_path).map_err(|source| AppError::Config {
        path: config_path.clone(),
        source,
    })?;
    let layout = RuntimeLayout::resolve(&config, &env)?;

    let (request, timeout) = launch::Overrides::from(&args).resolve(&config.connection);

    let follow = args.follow;
    let printer = Printer::new(args.json);
    let Started { mut session, .. } = launch::start(
        &config,
        &layout,
        &request,
        timeout,
        follow.then_some(&printer),
        follow,
    )?;

    if let Some(path) = args.screencap {
        save_screenshot(&session, &path, follow)?;
    }

    if follow {
        let outcome = events::follow_events(&session, &printer).map_err(AppError::Events)?;
        if outcome == FollowOutcome::Interrupted {
            session.shutdown();
            return Err(AppError::Interrupted);
        }
    }

    session.shutdown();
    Ok(0)
}

fn save_screenshot(session: &Session, path: &PathBuf, follow: bool) -> Result<(), AppError> {
    let reply = session.capture().map_err(|_| {
        AppError::Capture(CaptureError::Core {
            reason: "the core actor stopped".to_owned(),
        })
    })?;

    let deadline = Instant::now() + CAPTURE_REPLY_TIMEOUT;
    let png = loop {
        match reply.recv_timeout(TICK) {
            Ok(Ok(png)) => break png,
            Ok(Err(error)) => return Err(AppError::Capture(error)),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if signals::interrupted() => {
                return Err(AppError::Interrupted);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) if Instant::now() >= deadline => {
                return Err(AppError::Capture(CaptureError::Timeout {
                    after: CAPTURE_REPLY_TIMEOUT,
                }));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(AppError::Capture(CaptureError::Core {
                    reason: "the core actor stopped".to_owned(),
                }));
            }
        }
    };

    let (width, height) = png_size(&png).ok_or(AppError::InvalidScreenshot)?;
    fs::write(path, &png).map_err(|source| AppError::Screenshot {
        path: path.clone(),
        source,
    })?;

    launch::status(
        follow,
        format!(
            "screenshot: {} ({width}x{height}, {} bytes)",
            path.display(),
            png.len()
        ),
    );
    Ok(())
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    if bytes.len() < 24 || bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return None;
    }

    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn join_paths(layout: &RuntimeLayout) -> String {
    layout
        .core_lib_candidates()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_size_reads_the_ihdr() {
        let mut png = Vec::new();
        png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);

        assert_eq!(png_size(&png), Some((1920, 1080)));
    }

    #[test]
    fn png_size_rejects_other_data() {
        assert_eq!(png_size(b""), None);
        assert_eq!(png_size(b"not a png at all, definitely not"), None);

        let mut bad_signature = vec![0u8; 32];
        bad_signature[12..16].copy_from_slice(b"IHDR");
        assert_eq!(png_size(&bad_signature), None);
    }
}
