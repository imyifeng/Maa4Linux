//! Process-wide interruption flag shared by `run`, `stop` and `connect`.
//!
//! SIGINT (Ctrl-C) and SIGTERM (`maa4linux stop`) take the same path: they
//! only bump an atomic, which is async-signal-safe, and the command loop
//! reacts by asking MaaCore to stop.

use std::sync::atomic::{AtomicU8, Ordering};

static SIGNALS: AtomicU8 = AtomicU8::new(0);

extern "C" fn on_signal(_signal: libc::c_int) {
    SIGNALS.fetch_add(1, Ordering::SeqCst);
}

/// Reset the counter and install the handlers. Call once per command.
pub fn install() {
    SIGNALS.store(0, Ordering::SeqCst);
    // SAFETY: the handler only touches an atomic, which is async-signal-safe.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
}

/// How many stop requests have been received.
pub fn count() -> u8 {
    SIGNALS.load(Ordering::SeqCst)
}

pub fn interrupted() -> bool {
    count() > 0
}
