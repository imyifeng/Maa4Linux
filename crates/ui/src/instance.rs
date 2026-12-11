//! Single-instance guard for the GUI.
//!
//! The first launch binds `$XDG_RUNTIME_DIR/maa4linux/instance.sock` and
//! records its pid and start time in `instance.pid`. A second launch connects,
//! sends `activate`, reads the `ok` acknowledgement and exits without opening
//! a window or loading MaaCore. The first instance answers on a background
//! thread and brings its window forward.
//!
//! The pid record is advisory only: a socket is replaced when connecting to it
//! fails, never because the record failed to validate, so a live instance is
//! never unlinked by mistake.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The line a second launch sends to the running instance.
pub const ACTIVATE_REQUEST: &str = "activate";
/// The line the running instance answers with.
pub const ACTIVATE_ACK: &str = "ok";

const SOCKET_NAME: &str = "instance.sock";
const PID_NAME: &str = "instance.pid";
/// How long a launch waits for the running instance to answer.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Outcome of the single-instance handshake.
pub enum Start {
    /// This process owns the runtime and must open the window.
    Primary(Guard),
    /// A running instance was asked to activate; this process exits 0.
    Forwarded,
}

/// Keeps the socket and pid file for as long as the process owns the runtime.
pub struct Guard {
    socket: PathBuf,
    pid_file: PathBuf,
    listener: UnixListener,
}

impl Guard {
    /// Serve activation requests on a background thread.
    ///
    /// `notify` runs once per accepted activation, after the acknowledgement
    /// was written, so the UI can bring its window forward.
    pub fn spawn_accept_loop<F>(&self, notify: F) -> io::Result<JoinHandle<()>>
    where
        F: Fn() + Send + 'static,
    {
        let listener = self.listener.try_clone()?;
        std::thread::Builder::new()
            .name("maa4linux-instance".to_owned())
            .spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else {
                        continue;
                    };
                    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                    let request = read_line(&mut stream);
                    if !matches!(request.as_deref(), Ok(ACTIVATE_REQUEST)) {
                        continue;
                    }
                    if stream.write_all(ACTIVATE_ACK.as_bytes()).is_err()
                        || stream.write_all(b"\n").is_err()
                        || stream.flush().is_err()
                    {
                        continue;
                    }
                    notify();
                }
            })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Best effort: a crash leaves the socket behind and the next launch
        // replaces it after a failed connect.
        let _ = fs::remove_file(&self.socket);
        let _ = fs::remove_file(&self.pid_file);
    }
}

/// The default runtime directory: `$XDG_RUNTIME_DIR/maa4linux`, or
/// `temp_dir()/maa4linux-$UID` when the variable is missing.
pub fn runtime_dir(xdg_runtime_dir: Option<&OsStr>, temp_dir: &Path, uid: u32) -> PathBuf {
    match xdg_runtime_dir.filter(|value| !value.is_empty()) {
        Some(xdg) => PathBuf::from(xdg).join("maa4linux"),
        None => temp_dir.join(format!("maa4linux-{uid}")),
    }
}

/// Acquire the instance guard using the process environment.
pub fn start() -> io::Result<Start> {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR");
    let dir = runtime_dir(xdg.as_deref(), &std::env::temp_dir(), current_uid());
    start_in(&dir)
}

/// Acquire the instance guard inside `dir` (created with mode 700).
pub fn start_in(dir: &Path) -> io::Result<Start> {
    prepare_dir(dir)?;
    let socket = dir.join(SOCKET_NAME);
    let pid_file = dir.join(PID_NAME);

    match UnixStream::connect(&socket) {
        Ok(mut stream) => {
            // The running instance owns the runtime from here on. A missing
            // acknowledgement only means activation may not happen; it must
            // never make this launch open a second window.
            if let Err(error) = request_activation(&mut stream) {
                eprintln!("warn: instance: activation was not acknowledged: {error}");
            }
            return Ok(Start::Forwarded);
        }
        Err(error) if is_stale(&error) => warn_about_record(&pid_file),
        Err(error) => return Err(error),
    }

    // Only a socket nobody answered is removed. The pid record is watched but
    // never decides on its own.
    match fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let listener = UnixListener::bind(&socket)?;
    write_pid_record(&pid_file, &PidRecord::current())?;
    Ok(Start::Primary(Guard {
        socket,
        pid_file,
        listener,
    }))
}

/// The pid and process start time written next to the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PidRecord {
    pub pid: u32,
    /// Unix seconds at which the process started.
    pub started: u64,
}

impl PidRecord {
    /// The record describing this process.
    pub fn current() -> Self {
        let pid = std::process::id();
        let started = process_start_time(pid).unwrap_or_else(now_unix);
        Self { pid, started }
    }

    /// Parseable text form: one `key=value` pair per line.
    pub fn render(&self) -> String {
        format!("pid={}\nstarted={}\n", self.pid, self.started)
    }

    /// Read [`Self::render`] output; unknown keys are ignored.
    pub fn parse(text: &str) -> Option<Self> {
        let mut pid = None;
        let mut started = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            match key.trim() {
                "pid" => pid = value.trim().parse().ok(),
                "started" => started = value.trim().parse().ok(),
                _ => {}
            }
        }
        Some(Self {
            pid: pid?,
            started: started?,
        })
    }
}

fn prepare_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn write_pid_record(path: &Path, record: &PidRecord) -> io::Result<()> {
    fs::write(path, record.render())
}

fn read_pid_record(path: &Path) -> Option<PidRecord> {
    PidRecord::parse(&fs::read_to_string(path).ok()?)
}

fn read_line(stream: &mut UnixStream) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(&mut *stream).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Ask the running instance to activate; `Ok` means it acknowledged.
fn request_activation(stream: &mut UnixStream) -> io::Result<()> {
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(ACTIVATE_REQUEST.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let reply = read_line(stream)?;
    if reply == ACTIVATE_ACK {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected activation reply: {reply:?}"),
        ))
    }
}

fn is_stale(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
    )
}

fn warn_about_record(pid_file: &Path) {
    let Some(record) = read_pid_record(pid_file) else {
        return;
    };
    if !pid_alive(record.pid) {
        eprintln!(
            "info: instance: replacing the socket of dead pid {}",
            record.pid
        );
        return;
    }
    match process_start_time(record.pid) {
        Some(started) if started == record.started => eprintln!(
            "warn: instance: pid {} is alive but did not accept activation; replacing its socket",
            record.pid
        ),
        Some(_) => eprintln!(
            "warn: instance: {} looks reused by another process; replacing the stale socket",
            pid_file.display()
        ),
        None => eprintln!(
            "warn: instance: cannot read the start time of pid {}",
            record.pid
        ),
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn current_uid() -> u32 {
    // geteuid cannot fail.
    unsafe { libc::geteuid() }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Start time of `pid` in Unix seconds, from `/proc/<pid>/stat` and btime.
fn process_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may contain spaces and parentheses, so fields are
    // counted after its last `)`.
    let rest = stat.rsplit_once(')')?.1;
    let ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    Some(boot_time()? + ticks / clock_ticks())
}

fn boot_time() -> Option<u64> {
    let stat = fs::read_to_string("/proc/stat").ok()?;
    stat.lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse().ok())
}

fn clock_ticks() -> u64 {
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 { ticks as u64 } else { 100 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn primary(dir: &Path) -> Guard {
        match start_in(dir).expect("acquire") {
            Start::Primary(guard) => guard,
            Start::Forwarded => panic!("expected to become the primary instance"),
        }
    }

    #[test]
    fn first_launch_binds_and_second_launch_forwards() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("maa4linux");
        let guard = primary(&dir);

        assert!(dir.join(SOCKET_NAME).exists());
        assert!(dir.join(PID_NAME).exists());

        let (tx, rx) = mpsc::channel();
        guard
            .spawn_accept_loop(move || {
                let _ = tx.send(());
            })
            .unwrap();

        assert!(matches!(start_in(&dir).unwrap(), Start::Forwarded));
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the primary instance saw the activation");

        // The second launch must not replace the owner.
        let record = read_pid_record(&dir.join(PID_NAME)).expect("pid record");
        assert_eq!(record.pid, std::process::id());

        drop(guard);
        assert!(!dir.join(SOCKET_NAME).exists());
        assert!(!dir.join(PID_NAME).exists());
    }

    #[test]
    fn a_second_launch_sends_activate_and_reads_ok() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("listen.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_line(&mut stream).unwrap();
            assert_eq!(request, ACTIVATE_REQUEST);
            stream.write_all(b"ok\n").unwrap();
        });

        let mut stream = UnixStream::connect(&socket).unwrap();
        request_activation(&mut stream).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn an_unanswered_socket_is_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("maa4linux");
        fs::create_dir_all(&dir).unwrap();
        let socket = dir.join(SOCKET_NAME);
        // Dropping the listener leaves the socket file with nobody behind it.
        drop(UnixListener::bind(&socket).unwrap());
        assert!(socket.exists());

        let guard = primary(&dir);
        assert!(socket.exists());
        drop(guard);
    }

    #[test]
    fn the_runtime_directory_is_private() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("maa4linux");
        let guard = primary(&dir);
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(guard);
    }

    #[test]
    fn the_pid_record_round_trips() {
        let record = PidRecord {
            pid: 4242,
            started: 1_700_000_000,
        };
        let text = record.render();
        assert_eq!(text, "pid=4242\nstarted=1700000000\n");
        assert_eq!(PidRecord::parse(&text), Some(record));

        let current = PidRecord::current();
        assert_eq!(current.pid, std::process::id());
        assert!(current.started > 0);
        assert_eq!(PidRecord::parse(&current.render()), Some(current));
    }

    #[test]
    fn malformed_pid_records_are_rejected() {
        assert_eq!(PidRecord::parse(""), None);
        assert_eq!(PidRecord::parse("pid=12\n"), None);
        assert_eq!(PidRecord::parse("started=12\n"), None);
        assert_eq!(PidRecord::parse("pid=abc\nstarted=12\n"), None);
        assert_eq!(PidRecord::parse("pid=12\nstarted=oops\n"), None);
        assert_eq!(
            PidRecord::parse("# comment\npid=12\nstarted=34\nunknown=x\n"),
            Some(PidRecord {
                pid: 12,
                started: 34
            })
        );
    }

    #[test]
    fn runtime_dir_prefers_xdg_and_falls_back_to_the_uid() {
        let temp = Path::new("/tmp/elsewhere");
        assert_eq!(
            runtime_dir(Some(OsStr::new("/run/user/1000")), temp, 1000),
            PathBuf::from("/run/user/1000/maa4linux")
        );
        assert_eq!(
            runtime_dir(Some(OsStr::new("")), temp, 1000),
            PathBuf::from("/tmp/elsewhere/maa4linux-1000")
        );
        assert_eq!(
            runtime_dir(None, temp, 1000),
            PathBuf::from("/tmp/elsewhere/maa4linux-1000")
        );
    }
}
