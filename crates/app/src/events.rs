//! Printing the core event stream for `connect --follow`.

use std::io::{self, Write};
use std::time::Duration;

use maa::{CoreEvent, Session, SessionEvent};

use crate::signals;

/// How often the follower wakes up to notice Ctrl-C / SIGTERM.
const TICK: Duration = Duration::from_millis(100);

/// Renders events as human lines or one JSON object per line.
pub struct EventPrinter {
    json: bool,
}

impl EventPrinter {
    pub fn new(json: bool) -> Self {
        Self { json }
    }

    pub fn print(&self, event: &CoreEvent) -> io::Result<()> {
        let line = if self.json {
            event.json_line()
        } else {
            event.human_line()
        };

        let stdout = io::stdout();
        let mut output = stdout.lock();
        writeln!(output, "{line}")?;
        output.flush()
    }
}

/// Print core events until the session closes or a stop is requested.
///
/// A closed pipe (`maa4linux connect --follow | head`) is a normal stop.
pub fn follow_events(session: &Session, printer: &EventPrinter) -> io::Result<FollowOutcome> {
    loop {
        if signals::interrupted() {
            return Ok(FollowOutcome::Interrupted);
        }

        match session.events().recv_timeout(TICK) {
            Ok(SessionEvent::Core(event)) => {
                if let Err(error) = printer.print(&event) {
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(FollowOutcome::Closed);
                    }
                    return Err(error);
                }
            }
            Ok(SessionEvent::Closed) => return Ok(FollowOutcome::Closed),
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Ok(FollowOutcome::Closed);
            }
            Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowOutcome {
    Closed,
    Interrupted,
}

#[cfg(test)]
mod tests {
    use super::*;
    use maa::EventKind;

    #[test]
    fn json_and_human_rendering_share_the_event_kind() {
        let event = CoreEvent::from_message(10001, r#"{"what":"StartUp"}"#);
        assert_eq!(event.kind, EventKind::TaskChain);
        assert_eq!(event.human_line(), "[TaskChain] StartUp");
        assert!(event.json_line().contains("\"kind\":\"TaskChain\""));
    }
}
