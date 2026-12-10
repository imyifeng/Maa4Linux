//! Runtime robustness: repeated connect -> run -> stop cycles must not leak
//! actor threads, adb children, or crash logs.
//!
//! Run against a real emulator with:
//!
//! ```sh
//! MAA4LINUX_TEST_RUNTIME=/path/to/unpacked/maa \
//! MAA4LINUX_TEST_ADDRESS=emulator-5554 \
//! cargo test -p maa --test robustness -- --ignored --nocapture
//! ```
//!
//! The core library and resources come from `MAA4LINUX_TEST_RUNTIME`; the
//! session uses a temporary user directory so `asst.log` is fresh and the
//! development runtime is not polluted.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use maa::{
    ConnectRequest, ConnectState, CoreConfig, RealCoreFactory, RunOutcome, Session, SessionEvent,
    StartUpParams, TaskSpec, TouchMode,
};

const CYCLES: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(60);

fn runtime_root() -> PathBuf {
    std::env::var_os("MAA4LINUX_TEST_RUNTIME")
        .map(PathBuf::from)
        .expect("set MAA4LINUX_TEST_RUNTIME to an unpacked MAA Linux package")
}

fn address() -> String {
    std::env::var("MAA4LINUX_TEST_ADDRESS").unwrap_or_else(|_| "emulator-5554".to_owned())
}

fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task")
        .map(|entries| entries.count())
        .unwrap_or(0)
}

fn adb_process_count() -> usize {
    let output = Command::new("pgrep")
        .args(["-c", "-x", "adb"])
        .output()
        .expect("pgrep adb");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap_or(0)
}

fn wait_ready(session: &Session) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match session
            .events()
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(SessionEvent::Ready { .. }) => return,
            Ok(SessionEvent::InitFailed { reason }) => panic!("core init failed: {reason}"),
            Ok(_) => continue,
            Err(error) => panic!("core did not become ready: {error}"),
        }
    }
}

fn wait_connected(session: &Session) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match session
            .events()
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(SessionEvent::State(ConnectState::Connected { .. })) => return,
            Ok(SessionEvent::State(ConnectState::Failed { reason })) => {
                panic!("connect failed: {reason}")
            }
            Ok(_) => continue,
            Err(error) => panic!("connect did not finish: {error}"),
        }
    }
}

fn wait_run(session: &Session) -> RunOutcome {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match session
            .events()
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(SessionEvent::Run(outcome)) => return outcome,
            Ok(_) => continue,
            Err(error) => panic!("run did not finish: {error}"),
        }
    }
}

fn cycle(root: &Path, user_dir: &Path, address: &str) -> (usize, usize, RunOutcome) {
    let mut session = Session::spawn(Box::new(RealCoreFactory::new(CoreConfig {
        lib_path: root.join("libMaaCore.so"),
        resource_parent: root.to_path_buf(),
        user_dir: user_dir.to_path_buf(),
        cpu_ocr: true,
        kill_adb_on_exit: false,
    })));
    wait_ready(&session);

    let ack = session
        .connect(
            ConnectRequest::new("adb", address, "General", TouchMode::Maatouch),
            Duration::from_secs(30),
        )
        .expect("session open");
    ack.recv_timeout(TIMEOUT)
        .expect("connect acknowledgement")
        .expect("connect accepted");
    wait_connected(&session);

    let reply = session
        .run(vec![TaskSpec::StartUp(StartUpParams::default())])
        .expect("session open");
    reply
        .recv_timeout(TIMEOUT)
        .expect("run acknowledgement")
        .expect("run accepted");

    // Stop immediately: StartUp is still waiting for the main screen.
    let stop = session.stop().expect("session open");
    stop.recv_timeout(TIMEOUT)
        .expect("stop acknowledgement")
        .expect("stop accepted");

    let outcome = wait_run(&session);
    session.shutdown();

    (thread_count(), adb_process_count(), outcome)
}

#[test]
#[ignore = "requires a running emulator and MAA4LINUX_TEST_RUNTIME"]
fn twenty_cycles_do_not_grow_threads_adb_children_or_crash_logs() {
    let root = runtime_root();
    assert!(
        root.join("libMaaCore.so").is_file(),
        "no libMaaCore.so under {}",
        root.display()
    );
    let user = tempfile::tempdir().expect("temp user dir");
    let user_dir = user.path().join("user");

    let baseline_threads = thread_count();
    let baseline_adb = adb_process_count();
    let mut first_threads = None;
    let mut first_adb = None;

    for index in 0..CYCLES {
        let (threads, adb, outcome) = cycle(&root, &user_dir, &address());
        assert!(
            matches!(
                outcome,
                RunOutcome::Stopped { .. } | RunOutcome::Completed { .. }
            ),
            "cycle {index} ended with {outcome:?}"
        );
        println!("cycle {index}: threads={threads} adb={adb} outcome={outcome:?}");
        first_threads.get_or_insert(threads);
        first_adb.get_or_insert(adb);
    }

    let threads = thread_count();
    let adb = adb_process_count();
    println!(
        "threads: baseline={baseline_threads} first={first_threads:?} last={threads}; \
         adb: baseline={baseline_adb} first={first_adb:?} last={adb}"
    );
    assert!(
        threads <= first_threads.unwrap() + 1,
        "actor threads grew: {first_threads:?} -> {threads}"
    );
    assert!(
        adb <= first_adb.unwrap() + 1,
        "adb processes grew: {first_adb:?} -> {adb}"
    );

    let log = user_dir.join("debug/asst.log");
    if log.is_file() {
        let text = std::fs::read_to_string(&log).expect("read asst.log");
        let lower = text.to_lowercase();
        assert!(!lower.contains("crash"), "asst.log reports a crash");
        assert!(!lower.contains("fatal"), "asst.log reports a fatal error");
    }
    assert!(
        !user_dir.join("debug/crash.log").exists(),
        "MaaCore produced crash.log"
    );
}
