//! Integration tests for `runtime install` against a local HTTP fixture server.
//!
//! The server speaks just enough HTTP/1.1 for the installer: a release JSON,
//! Range requests (206/416), plain 200, 404, and connections cut mid-body.

mod common;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use common::{TestEnv, run, stderr, stdout};
use serde_json::Value;

const PACKAGE: &str = "MAA-v1.2.3-linux-x86_64.tar.gz";
const ASSET_PATH: &str = "/MAA-v1.2.3-linux-x86_64.tar.gz";

// ---------------------------------------------------------------------------
// Fixture package
// ---------------------------------------------------------------------------

/// A loadable `libMaaCore.so` fixture.
///
/// `runtime install` must dlopen the freshly installed core and read
/// `AsstGetVersion`, so every successful install test needs a real shared
/// object. Compile a tiny stub once per test binary instead of shipping an
/// architecture-specific binary in the repository.
fn core_stub() -> &'static [u8] {
    static STUB: OnceLock<Vec<u8>> = OnceLock::new();
    STUB.get_or_init(|| {
        let directory =
            std::env::temp_dir().join(format!("maa4linux-core-stub-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("stub directory");
        let source = directory.join("stub.c");
        fs::write(&source, CORE_STUB_SOURCE).expect("stub source");
        let library = directory.join("libMaaCore.so");

        let output = Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(&library)
            .arg(&source)
            .output()
            .expect("cc is required for the install integration tests");
        assert!(
            output.status.success(),
            "cannot compile the core stub: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        fs::read(&library).expect("stub library")
    })
}

const CORE_STUB_SOURCE: &str = r#"
const char *AsstGetVersion(void) { return "v1.2.3"; }
#define STUB(name) void name(void) {}
STUB(AsstAppendTask) STUB(AsstAsyncClick) STUB(AsstAsyncConnect)
STUB(AsstAsyncScreencap) STUB(AsstBackToHome) STUB(AsstConnected)
STUB(AsstCreate) STUB(AsstCreateEx) STUB(AsstDestroy) STUB(AsstGetImage)
STUB(AsstGetImageBgr) STUB(AsstGetNullSize) STUB(AsstGetTasksList)
STUB(AsstGetUUID) STUB(AsstLoadResource) STUB(AsstLog) STUB(AsstRunning)
STUB(AsstSetConnectionExtras) STUB(AsstSetInstanceOption)
STUB(AsstSetStaticOption) STUB(AsstSetTaskParams) STUB(AsstSetUserDir)
STUB(AsstStart) STUB(AsstStop)
"#;

fn fixture_package(core: &[u8]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);

    let mut add = |path: &str, data: &[u8], mode: u32| {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        builder
            .append_data(&mut header, path, data)
            .expect("append fixture entry");
    };
    add("libMaaCore.so", core, 0o644);
    add("resource/tasks/tasks.json", b"{\"tasks\":[]}", 0o644);
    add("maa", b"#!/bin/sh\n", 0o755);

    builder
        .into_inner()
        .expect("gzip writer")
        .finish()
        .expect("gzip")
}

// ---------------------------------------------------------------------------
// Local fixture server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetMode {
    Full { range_support: bool },
    Cut { after: usize },
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    path: String,
    range: Option<u64>,
}

struct State {
    package: Vec<u8>,
    release_body: String,
    release_status: u16,
    asset_mode: AssetMode,
    requests: Vec<Request>,
}

struct TestServer {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TestServer {
    fn start(package: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("local addr");
        let asset_url = format!("http://{address}{ASSET_PATH}");
        let release_body = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [{
                "name": PACKAGE,
                "browser_download_url": asset_url,
            }]
        })
        .to_string();

        let state = Arc::new(Mutex::new(State {
            package,
            release_body,
            release_status: 200,
            asset_mode: AssetMode::Full {
                range_support: true,
            },
            requests: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => handle(stream, &thread_state),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            address,
            state,
            stop,
            thread: Some(thread),
        }
    }

    fn release_api(&self) -> String {
        format!("http://{}/releases/latest", self.address)
    }

    fn set_asset_mode(&self, mode: AssetMode) {
        self.state.lock().expect("state").asset_mode = mode;
    }

    fn set_release_status(&self, status: u16) {
        self.state.lock().expect("state").release_status = status;
    }

    fn requests(&self) -> Vec<Request> {
        self.state.lock().expect("state").requests.clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle(mut stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Some((path, headers)) = read_request(&mut stream) else {
        return;
    };
    let range = headers.get("range").and_then(|value| parse_range(value));

    let (mode, package, release_status, release_body) = {
        let mut state = state.lock().expect("state");
        state.requests.push(Request {
            path: path.clone(),
            range,
        });
        (
            state.asset_mode,
            state.package.clone(),
            state.release_status,
            state.release_body.clone(),
        )
    };

    if path == "/releases/latest" {
        if release_status != 200 {
            respond(&mut stream, 404, &[], b"no release");
        } else {
            let response_headers =
                vec![("Content-Length".to_owned(), release_body.len().to_string())];
            respond(&mut stream, 200, &response_headers, release_body.as_bytes());
        }
        return;
    }

    if path != ASSET_PATH {
        respond(&mut stream, 404, &[], b"not found");
        return;
    }

    match mode {
        AssetMode::Missing => respond(&mut stream, 404, &[], b"asset missing"),
        AssetMode::Full { range_support } => {
            let length = package.len() as u64;
            if let Some(start) = range {
                if start >= length {
                    respond(
                        &mut stream,
                        416,
                        &[("Content-Range".to_owned(), format!("bytes */{length}"))],
                        b"",
                    );
                } else if range_support {
                    let body = &package[start as usize..];
                    respond(
                        &mut stream,
                        206,
                        &[
                            ("Content-Length".to_owned(), body.len().to_string()),
                            (
                                "Content-Range".to_owned(),
                                format!("bytes {start}-{}/{length}", length - 1),
                            ),
                            ("Accept-Ranges".to_owned(), "bytes".to_owned()),
                        ],
                        body,
                    );
                } else {
                    respond(&mut stream, 200, &[], &package);
                }
            } else {
                respond(&mut stream, 200, &[], &package);
            }
        }
        AssetMode::Cut { after } => {
            let length = package.len();
            let written = after.min(length);
            let head =
                format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&package[..written]);
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, HashMap<String, String>)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let mut parts = request_line.split_whitespace();
    let _method = parts.next()?;
    let path = parts.next()?.to_owned();

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }

    Some((path, headers))
}

fn parse_range(value: &str) -> Option<u64> {
    value
        .strip_prefix("bytes=")?
        .split('-')
        .next()?
        .parse()
        .ok()
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(String, String)], body: &[u8]) {
    let reason = match status {
        200 => "OK",
        206 => "Partial Content",
        404 => "Not Found",
        416 => "Range Not Satisfiable",
        _ => "Error",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");

    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn package_path(env: &TestEnv) -> std::path::PathBuf {
    env.downloads_dir().join(PACKAGE)
}

fn metadata(env: &TestEnv) -> Value {
    let text =
        fs::read_to_string(env.runtime_root().join(".installed.json")).expect("installed metadata");
    serde_json::from_str(&text).expect("valid metadata json")
}

fn install_command(env: &TestEnv, server: &TestServer) -> std::process::Command {
    let mut command = env.command();
    command
        .env("MAA4LINUX_RELEASE_API", server.release_api())
        .args(["runtime", "install"]);
    command
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn downloads_verifies_and_installs_a_runtime() {
    let server = TestServer::start(fixture_package(core_stub()));
    let env = TestEnv::new();

    let output = run(&mut install_command(&env, &server));
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("已安装 v1.2.3"),
        "{}",
        stdout(&output)
    );

    assert_eq!(
        fs::read(env.runtime_root().join("libMaaCore.so")).expect("library"),
        core_stub()
    );
    assert!(
        env.runtime_root()
            .join("resource")
            .join("tasks")
            .join("tasks.json")
            .is_file()
    );
    assert!(package_path(&env).is_file(), "completed package is kept");
    assert!(!env.downloads_dir().join(format!("{PACKAGE}.part")).exists());

    let metadata = metadata(&env);
    assert_eq!(metadata["version"], "v1.2.3");
    assert!(
        metadata["source"]
            .as_str()
            .expect("source")
            .starts_with("http://")
    );
    assert!(
        metadata["installed_at"]
            .as_str()
            .expect("time")
            .ends_with('Z')
    );
}

#[test]
fn resumes_a_partial_download_with_a_range_request() {
    let package = fixture_package(core_stub());
    let server = TestServer::start(package.clone());
    let env = TestEnv::new();

    let part = env.downloads_dir().join(format!("{PACKAGE}.part"));
    fs::create_dir_all(part.parent().expect("downloads")).expect("downloads dir");
    fs::write(&part, &package[..40]).expect("seed partial download");

    let output = run(&mut install_command(&env, &server));
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(env.runtime_root().join("libMaaCore.so").is_file());
    assert!(package_path(&env).is_file());
    assert!(!part.exists());

    let asset_requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == ASSET_PATH)
        .collect();
    assert_eq!(asset_requests.len(), 1);
    assert_eq!(asset_requests[0].range, Some(40));
}

#[test]
fn a_missing_asset_exits_4_with_a_next_step() {
    let server = TestServer::start(fixture_package(core_stub()));
    server.set_asset_mode(AssetMode::Missing);
    let env = TestEnv::new();

    let output = run(&mut install_command(&env, &server));
    assert_eq!(output.status.code(), Some(4));
    let message = stderr(&output);
    assert!(message.contains("HTTP 404"), "{message}");
    assert!(message.contains("next:"), "{message}");
    assert!(message.contains("--from"), "{message}");
    assert!(!env.runtime_root().exists());
}

#[test]
fn an_unreachable_release_index_exits_4() {
    let server = TestServer::start(fixture_package(core_stub()));
    server.set_release_status(404);
    let env = TestEnv::new();

    let output = run(&mut install_command(&env, &server));
    assert_eq!(output.status.code(), Some(4));
    let message = stderr(&output);
    assert!(message.contains("HTTP 404"), "{message}");
    assert!(message.contains("next:"), "{message}");
    assert!(!env.runtime_root().exists());
}

#[test]
fn an_interrupted_download_keeps_the_part_file_and_resumes_on_rerun() {
    let package = fixture_package(core_stub());
    let server = TestServer::start(package.clone());
    let env = TestEnv::new();

    server.set_asset_mode(AssetMode::Cut { after: 40 });
    let first = run(&mut install_command(&env, &server));
    assert_eq!(first.status.code(), Some(4), "stderr: {}", stderr(&first));
    assert!(stderr(&first).contains("断点续传"), "{}", stderr(&first));

    let part = env.downloads_dir().join(format!("{PACKAGE}.part"));
    assert_eq!(fs::metadata(&part).expect("part file").len(), 40);
    assert!(!env.runtime_root().exists());

    server.set_asset_mode(AssetMode::Full {
        range_support: true,
    });
    let second = run(&mut install_command(&env, &server));
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert!(env.runtime_root().join("libMaaCore.so").is_file());
    assert!(!part.exists());

    let asset_requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.path == ASSET_PATH)
        .collect();
    assert_eq!(asset_requests.len(), 2);
    assert_eq!(asset_requests[1].range, Some(40));
}

#[test]
fn a_corrupt_package_is_rejected_and_the_old_runtime_survives() {
    let server = TestServer::start(b"definitely not a gzip archive".to_vec());
    let env = TestEnv::new();
    env.create_usable_runtime("v0.0.1");
    let old_library =
        fs::read(env.runtime_root().join("lib").join("libMaaCore.so")).expect("old library");

    let mut command = install_command(&env, &server);
    command.arg("--force");
    let output = run(&mut command);

    assert_eq!(output.status.code(), Some(4), "stderr: {}", stderr(&output));
    assert!(stderr(&output).contains("损坏"), "{}", stderr(&output));
    assert_eq!(
        fs::read(env.runtime_root().join("lib").join("libMaaCore.so")).expect("old library"),
        old_library
    );
    assert!(metadata(&env)["version"] == "v0.0.1");
    assert!(
        !env.downloads_dir().join(format!("{PACKAGE}.part")).exists(),
        "a known-bad partial file must not poison retries"
    );
}

#[test]
fn an_installed_runtime_is_skipped_without_touching_the_network() {
    let server = TestServer::start(fixture_package(core_stub()));
    let env = TestEnv::new();
    env.create_usable_runtime("v6.23.3");

    let output = run(&mut install_command(&env, &server));
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("已存在 v6.23.3，跳过"),
        "{}",
        stdout(&output)
    );
    assert!(server.requests().is_empty(), "the network must not be used");
    assert_eq!(metadata(&env)["version"], "v6.23.3");
}

#[test]
fn force_reinstalls_over_the_existing_runtime() {
    let server = TestServer::start(fixture_package(core_stub()));
    let env = TestEnv::new();
    env.create_usable_runtime("v0.0.1");
    assert_eq!(
        fs::read(env.runtime_root().join("lib").join("libMaaCore.so")).expect("old"),
        b"old core"
    );

    let mut command = install_command(&env, &server);
    command.arg("--force");
    let output = run(&mut command);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("已安装 v1.2.3"),
        "{}",
        stdout(&output)
    );

    assert_eq!(
        fs::read(env.runtime_root().join("libMaaCore.so")).expect("new"),
        core_stub()
    );
    assert!(
        !env.runtime_root().join("lib").exists(),
        "the old ticket layout must be replaced as a whole"
    );
    assert!(metadata(&env)["version"] == "v1.2.3");
    assert!(
        fs::read_dir(env.data_root())
            .expect("data root")
            .filter_map(Result::ok)
            .all(|entry| !entry.file_name().to_string_lossy().contains(".old-"))
    );
}

#[test]
fn from_an_existing_directory_links_instead_of_copying() {
    let env = TestEnv::new();
    let source = env.root().join("existing-maa");
    fs::create_dir_all(source.join("lib")).expect("lib");
    fs::write(source.join("lib").join("libMaaCore.so"), core_stub()).expect("lib");
    fs::create_dir_all(source.join("resource").join("tasks")).expect("tasks");
    fs::write(
        source.join(".installed.json"),
        r#"{"version":"v6.23.3","source":"user","installed_at":"2026-12-10T16:00:00Z"}"#,
    )
    .expect("metadata");

    let output = run(env
        .command()
        .args(["runtime", "install", "--from"])
        .arg(&source));
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("已接管"), "{}", stdout(&output));

    let link = fs::symlink_metadata(env.runtime_root()).expect("runtime symlink");
    assert!(link.file_type().is_symlink());
    assert_eq!(
        fs::canonicalize(env.runtime_root()).expect("runtime target"),
        fs::canonicalize(&source).expect("source")
    );
    assert_eq!(
        fs::read(env.runtime_root().join("lib").join("libMaaCore.so")).expect("linked core"),
        core_stub()
    );
    assert_eq!(metadata(&env)["version"], "v1.2.3");
}

#[test]
fn from_a_local_archive_installs_without_network_access() {
    let env = TestEnv::new();
    let archive = env.root().join(PACKAGE);
    fs::write(&archive, fixture_package(core_stub())).expect("local package");

    let output = run(env
        .command()
        .args(["runtime", "install", "--from"])
        .arg(&archive));
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("已安装 v1.2.3"),
        "{}",
        stdout(&output)
    );
    assert_eq!(
        fs::read(env.runtime_root().join("libMaaCore.so")).expect("core"),
        core_stub()
    );

    let metadata = metadata(&env);
    assert_eq!(metadata["version"], "v1.2.3");
    assert!(
        metadata["source"]
            .as_str()
            .expect("source")
            .starts_with("file://"),
        "{metadata}"
    );
}

/// Real dlopen against an unpacked official package.
///
/// Run with:
/// `MAA4LINUX_TEST_RUNTIME=/path/to/maa cargo test -p maa4linux --test install -- --ignored`
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME pointing at an unpacked MAA Linux package"]
fn real_directory_takeover_probes_the_version_and_reuses_it_when_skipping() {
    let real = std::env::var_os("MAA4LINUX_TEST_RUNTIME")
        .expect("set MAA4LINUX_TEST_RUNTIME to an unpacked MAA Linux package");
    let real = std::path::PathBuf::from(real);

    let env = TestEnv::new();
    let source = env.root().join("existing-maa");
    fs::create_dir_all(&source).expect("source dir");
    for entry in fs::read_dir(&real).expect("read real runtime") {
        let entry = entry.expect("dir entry");
        std::os::unix::fs::symlink(entry.path(), source.join(entry.file_name()))
            .expect("link runtime entry");
    }

    let output = run(env
        .command()
        .args(["runtime", "install", "--from"])
        .arg(&source));
    assert!(output.status.success(), "stderr: {}", stderr(&output));

    let metadata = metadata(&env);
    let version = metadata["version"].as_str().expect("version");
    assert!(version.starts_with('v'), "version: {version}");

    let second = run(env
        .command()
        .args(["runtime", "install", "--from"])
        .arg(&source));
    assert!(second.status.success(), "stderr: {}", stderr(&second));
    assert!(
        stdout(&second).contains(&format!("已存在 {version}，跳过")),
        "{}",
        stdout(&second)
    );
}
