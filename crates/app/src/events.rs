//! Printing the core event stream for `connect --follow`.

use std::io::{self, Write};

use maa::{CoreEvent, Session, SessionEvent};

/// Renders events as human lines or one JSON object per line.
pub struct Printer {
    json: bool,
}

impl Printer {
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

/// Print core events until the session closes (or the process is interrupted).
///
/// A closed pipe (`maa4linux connect --follow | head`) is a normal stop.
pub fn follow(session: &Session, printer: &Printer) -> io::Result<()> {
    loop {
        match session.events().recv() {
            Ok(SessionEvent::Core(event)) => {
                if let Err(error) = printer.print(&event) {
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(error);
                }
            }
            Ok(SessionEvent::Closed) | Err(_) => return Ok(()),
            Ok(_) => {}
        }
    }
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
