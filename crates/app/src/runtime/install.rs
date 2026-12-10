//! `runtime install`: fetch, resume, verify and atomically install a runtime.
//!
//! The official Linux package is a 239 MB `.tar.gz`. The archive is downloaded
//! into `<data>/downloads` with HTTP Range resume, verified by walking the gzip
//! stream and the tar structure, extracted into a temporary sibling of the
//! runtime root, and finally swapped into place with `rename`. Until the swap
//! succeeds the existing runtime is never touched.

use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use serde_json::Value;
use tar::Archive;

use crate::paths::{RuntimeLayout, core_lib_in, resource_root_in};

use super::CoreLoader;

/// Release index used when `MAA4LINUX_RELEASE_API` is not set.
pub const DEFAULT_RELEASE_API: &str =
    "https://api.github.com/repos/MaaAssistantArknights/MaaAssistantArknights/releases/latest";

/// Suffix shared by the official Linux x86_64 runtime assets.
pub const ASSET_SUFFIX: &str = "-linux-x86_64.tar.gz";

/// How much extra room to leave after a completed download, so a full disk
/// fails with a clear message instead of a confusing mid-write error.
const SPACE_MARGIN: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub force: bool,
    /// An existing MAA directory or a local `.tar.gz` package.
    pub from: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Download,
    LocalArchive,
    LinkedDirectory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Skipped {
        version: Option<String>,
    },
    Installed {
        version: String,
        source: String,
        root: PathBuf,
        method: Method,
    },
}

/// Human-facing result line printed by the CLI.
pub fn message(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Skipped {
            version: Some(version),
        } => format!("已存在 {version}，跳过（使用 --force 重新安装）\n"),
        Outcome::Skipped { version: None } => {
            "已存在运行时（版本未知），跳过（使用 --force 重新安装）\n".to_owned()
        }
        Outcome::Installed {
            version: _,
            source,
            root,
            method: Method::LinkedDirectory,
        } => format!(
            "已接管已有 MAA 目录 {source}\n运行时：{}（符号链接，未复制资源）\n",
            root.display()
        ),
        Outcome::Installed {
            version,
            source,
            root,
            ..
        } => format!("已安装 {version} 到 {}\n来源：{source}\n", root.display()),
    }
}

// ---------------------------------------------------------------------------
// Network seam
// ---------------------------------------------------------------------------

/// The network boundary of the installer.
pub trait Fetcher {
    fn get(&self, url: &str, range_start: Option<u64>) -> Result<HttpResponse, FetchError>;
}

pub struct HttpResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<ContentRange>,
    pub body: Box<dyn Read>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRange {
    pub start: Option<u64>,
    pub end: Option<u64>,
    pub total: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("网络错误：{0}")]
    Transport(String),
}

/// Production HTTP client (rustls via `ureq`).
pub struct HttpFetcher {
    agent: ureq::Agent,
}

impl HttpFetcher {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(30))
            .timeout_read(Duration::from_secs(60))
            .timeout_write(Duration::from_secs(30))
            .user_agent(concat!("maa4linux/", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent }
    }
}

impl Default for HttpFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetcher for HttpFetcher {
    fn get(&self, url: &str, range_start: Option<u64>) -> Result<HttpResponse, FetchError> {
        let mut request = self.agent.get(url);
        if let Some(start) = range_start {
            request = request.set("Range", &format!("bytes={start}-"));
        }

        let response = match request.call() {
            Ok(response) => response,
            // 4xx/5xx are expected outcomes (404, 416); only transport failures
            // are errors at this layer.
            Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(error)) => {
                return Err(FetchError::Transport(error.to_string()));
            }
        };

        let status = response.status();
        let content_length = response
            .header("Content-Length")
            .and_then(|value| value.trim().parse().ok());
        let content_range = response
            .header("Content-Range")
            .and_then(parse_content_range);

        Ok(HttpResponse {
            status,
            content_length,
            content_range,
            body: response.into_reader(),
        })
    }
}

fn parse_content_range(raw: &str) -> Option<ContentRange> {
    let rest = raw.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        value => Some(value.parse().ok()?),
    };
    if range.trim() == "*" {
        return Some(ContentRange {
            start: None,
            end: None,
            total,
        });
    }
    let (start, end) = range.split_once('-')?;
    Some(ContentRange {
        start: Some(start.trim().parse().ok()?),
        end: Some(end.trim().parse().ok()?),
        total,
    })
}

// ---------------------------------------------------------------------------
// Disk seam
// ---------------------------------------------------------------------------

pub trait DiskSpace {
    /// Free bytes available to the current user under `path`.
    fn available(&self, path: &Path) -> io::Result<u64>;
}

pub struct SystemDisk;

impl DiskSpace for SystemDisk {
    fn available(&self, path: &Path) -> io::Result<u64> {
        use std::os::unix::ffi::OsStrExt;

        let raw = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
        let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(raw.as_ptr(), &mut stats) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub struct Installer<'a> {
    pub fetcher: &'a dyn Fetcher,
    pub disk: &'a dyn DiskSpace,
    pub loader: &'a dyn CoreLoader,
}

impl Installer<'_> {
    pub fn install(
        &self,
        layout: &RuntimeLayout,
        options: &Options,
        release_api: &str,
    ) -> Result<Outcome, InstallError> {
        if let Some(from) = &options.from
            && !from.is_dir()
            && !from.is_file()
        {
            return Err(InstallError::FromMissing { path: from.clone() });
        }

        let root = &layout.runtime_root;
        if runtime_is_usable(root) && !options.force {
            return Ok(Outcome::Skipped {
                version: self.effective_version(root),
            });
        }

        match &options.from {
            Some(from) if from.is_dir() => self.install_from_directory(layout, from),
            Some(from) => self.install_from_archive(layout, from),
            None => self.install_from_release(layout, release_api),
        }
    }

    /// Load the core from `root` and ask it for its version.
    fn probe_version(&self, root: &Path) -> Option<String> {
        let lib = core_lib_in(root)?;
        self.loader
            .load_version(&lib)
            .ok()
            .map(|version| version.trim().to_owned())
            .filter(|version| !version.is_empty())
    }

    /// Version written into `.installed.json`. Official packages ship no
    /// checksum, so loading the core and reading `AsstGetVersion` is the
    /// evidence that the artifact actually works.
    fn verified_version(&self, root: &Path, archive: bool) -> Result<String, InstallError> {
        let lib = core_lib_in(root).ok_or_else(|| InstallError::CoreProbe {
            path: root.to_path_buf(),
            reason: format!("missing {}", maa::CORE_LIB_NAME),
            archive,
        })?;
        let version = self
            .loader
            .load_version(&lib)
            .map_err(|reason| InstallError::CoreProbe {
                path: root.to_path_buf(),
                reason,
                archive,
            })?;
        let version = version.trim();
        if version.is_empty() {
            return Err(InstallError::CoreProbe {
                path: root.to_path_buf(),
                reason: "AsstGetVersion returned an empty string".to_owned(),
                archive,
            });
        }
        Ok(version.to_owned())
    }

    /// Version shown when a runtime is skipped. Metadata is cheap; when it is
    /// missing or says "unknown" (old installs), ask the core itself.
    fn effective_version(&self, root: &Path) -> Option<String> {
        match installed_version(root) {
            Some(version) if version != "unknown" && !version.trim().is_empty() => Some(version),
            other => self.probe_version(root).or(other),
        }
    }

    fn install_from_release(
        &self,
        layout: &RuntimeLayout,
        release_api: &str,
    ) -> Result<Outcome, InstallError> {
        let release = discover_release(self.fetcher, release_api)?;
        let downloads = layout.downloads_dir();
        create_dir_all(&downloads, "创建下载目录")?;

        let final_path = downloads.join(&release.filename);
        let part_path = downloads.join(format!("{}.part", release.filename));

        let info = match verify_archive(&final_path) {
            Ok(info) => info,
            Err(_) => {
                // A stale or corrupt cached archive must not poison retries.
                let _ = fs::remove_file(&final_path);
                self.fetch_archive(&release.url, &part_path, &final_path, &downloads)?
            }
        };

        let prepared = self.prepare_runtime(layout, &final_path, &info)?;
        let version = self.verified_version(prepared.path(), true)?;
        self.commit_install(
            layout,
            prepared.keep(),
            version,
            release.url,
            Method::Download,
        )
    }

    fn install_from_archive(
        &self,
        layout: &RuntimeLayout,
        archive: &Path,
    ) -> Result<Outcome, InstallError> {
        let source = fs::canonicalize(archive).map_err(|source| InstallError::Io {
            action: "读取本地运行时包",
            path: archive.to_path_buf(),
            source,
        })?;
        let info = verify_archive(&source)?;
        let origin = file_source(&source);

        let prepared = self.prepare_runtime(layout, &source, &info)?;
        let version = self.verified_version(prepared.path(), true)?;
        self.commit_install(
            layout,
            prepared.keep(),
            version,
            origin,
            Method::LocalArchive,
        )
    }

    /// Take over an unpacked MAA directory with a symlink; nothing is copied.
    fn install_from_directory(
        &self,
        layout: &RuntimeLayout,
        directory: &Path,
    ) -> Result<Outcome, InstallError> {
        let source = fs::canonicalize(directory).map_err(|source| InstallError::Io {
            action: "读取已有 MAA 目录",
            path: directory.to_path_buf(),
            source,
        })?;

        if core_lib_in(&source).is_none() {
            return Err(InstallError::NotARuntime {
                path: source,
                missing: "libMaaCore.so",
            });
        }
        if resource_root_in(&source).is_none() {
            return Err(InstallError::NotARuntime {
                path: source,
                missing: "resource/tasks",
            });
        }

        let version = self.verified_version(&source, false)?;
        let origin = file_source(&source);

        let root = &layout.runtime_root;
        let same_directory = fs::canonicalize(root).ok().as_deref() == Some(source.as_path());
        if same_directory {
            write_metadata(&source, &version, &origin)?;
            return Ok(Outcome::Installed {
                version,
                source: origin,
                root: root.clone(),
                method: Method::LinkedDirectory,
            });
        }

        let parent = ensure_parent(root)?;
        let link = unique_path(&parent, ".maa4linux-link");
        std::os::unix::fs::symlink(&source, &link).map_err(|source_error| InstallError::Io {
            action: "创建运行时符号链接",
            path: link.clone(),
            source: source_error,
        })?;

        self.commit_install(layout, link, version, origin, Method::LinkedDirectory)
    }

    /// Write the evidence metadata and swap `prepared` into the runtime root.
    ///
    /// Used by the download, local-archive and linked-directory paths so the
    /// metadata/commit/rollback sequence exists once. `prepared` must already
    /// be kept (or be a symlink); it is removed if the commit fails.
    fn commit_install(
        &self,
        layout: &RuntimeLayout,
        prepared: PathBuf,
        version: String,
        source: String,
        method: Method,
    ) -> Result<Outcome, InstallError> {
        // Writing metadata before the swap keeps a failed swap from leaving a
        // runtime directory with stale metadata.
        write_metadata(&prepared, &version, &source)?;
        if let Err(error) = commit_runtime(&layout.runtime_root, &prepared) {
            remove_path(&prepared);
            return Err(error);
        }

        Ok(Outcome::Installed {
            version,
            source,
            root: layout.runtime_root.clone(),
            method,
        })
    }

    /// Extract a verified archive into a temporary sibling of the runtime root.
    fn prepare_runtime(
        &self,
        layout: &RuntimeLayout,
        archive: &Path,
        info: &ArchiveInfo,
    ) -> Result<tempfile::TempDir, InstallError> {
        let root = &layout.runtime_root;
        let parent = ensure_parent(root)?;
        ensure_space(self.disk, &parent, info.uncompressed_bytes, "解压运行时")?;
        extract_archive(archive, &parent)
    }

    fn fetch_archive(
        &self,
        url: &str,
        part: &Path,
        final_path: &Path,
        downloads: &Path,
    ) -> Result<ArchiveInfo, InstallError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let offset = file_len(part).unwrap_or(0);
            let response = self
                .fetcher
                .get(url, (offset > 0).then_some(offset))
                .map_err(|error| InstallError::Network {
                    url: url.to_owned(),
                    reason: error.to_string(),
                })?;

            match response.status {
                200 => {
                    // The server ignored Range (or this is a fresh download):
                    // start from zero rather than appending at the wrong offset.
                    if offset > 0 {
                        truncate_file(part)?;
                    }
                    let total = response.content_length;
                    let written =
                        stream_body(response, part, 0, false, total, downloads, self.disk)?;
                    if total.is_some_and(|total| written != total) {
                        return Err(InstallError::Interrupted {
                            part: part.to_path_buf(),
                            downloaded: written,
                            reason: "连接提前结束".to_owned(),
                        });
                    }
                    return verify_and_finalize(part, final_path);
                }
                206 => {
                    let range = response
                        .content_range
                        .ok_or_else(|| InstallError::Protocol {
                            url: url.to_owned(),
                            reason: "206 响应缺少 Content-Range".to_owned(),
                        })?;
                    let (Some(start), Some(total)) = (range.start, range.total) else {
                        return Err(InstallError::Protocol {
                            url: url.to_owned(),
                            reason: "Content-Range 缺少起点或总大小".to_owned(),
                        });
                    };
                    if start != offset {
                        // Somebody rewrote the partial file underneath us.
                        truncate_file(part)?;
                        if attempt >= 3 {
                            return Err(InstallError::Protocol {
                                url: url.to_owned(),
                                reason: format!("服务器从 {start} 续传，但本地偏移是 {offset}"),
                            });
                        }
                        continue;
                    }
                    let written = stream_body(
                        response,
                        part,
                        offset,
                        true,
                        Some(total),
                        downloads,
                        self.disk,
                    )?;
                    if written != total {
                        return Err(InstallError::Interrupted {
                            part: part.to_path_buf(),
                            downloaded: written,
                            reason: "连接提前结束".to_owned(),
                        });
                    }
                    return verify_and_finalize(part, final_path);
                }
                416 => {
                    // The range starts past the end. If our partial file is
                    // exactly the complete package, finish it locally.
                    if offset > 0
                        && response.content_range.and_then(|range| range.total) == Some(offset)
                    {
                        return verify_and_finalize(part, final_path);
                    }
                    truncate_file(part)?;
                    if attempt >= 3 {
                        return Err(InstallError::HttpStatus {
                            url: url.to_owned(),
                            status: 416,
                        });
                    }
                    continue;
                }
                status => {
                    return Err(InstallError::HttpStatus {
                        url: url.to_owned(),
                        status,
                    });
                }
            }
        }
    }
}

fn stream_body(
    response: HttpResponse,
    part: &Path,
    already: u64,
    append: bool,
    total: Option<u64>,
    downloads: &Path,
    disk: &dyn DiskSpace,
) -> Result<u64, InstallError> {
    if let Some(total) = total {
        ensure_space(disk, downloads, total.saturating_sub(already), "下载运行时")?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(part)
        .map_err(|source| InstallError::Io {
            action: "写入下载文件",
            path: part.to_path_buf(),
            source,
        })?;

    let mut progress = Progress::new(already, total);
    let mut reader = response.body;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut written = already;

    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) => {
                return Err(InstallError::Interrupted {
                    part: part.to_path_buf(),
                    downloaded: written,
                    reason: error.to_string(),
                });
            }
        };
        file.write_all(&buffer[..count])
            .map_err(|source| InstallError::Io {
                action: "写入下载文件",
                path: part.to_path_buf(),
                source,
            })?;
        written += count as u64;
        progress.advance(count as u64);
    }

    file.flush().map_err(|source| InstallError::Io {
        action: "写入下载文件",
        path: part.to_path_buf(),
        source,
    })?;
    progress.finish();
    Ok(written)
}

fn verify_and_finalize(part: &Path, final_path: &Path) -> Result<ArchiveInfo, InstallError> {
    match verify_archive(part) {
        Ok(info) => {
            fs::rename(part, final_path).map_err(|source| InstallError::Io {
                action: "保存运行时包",
                path: final_path.to_path_buf(),
                source,
            })?;
            Ok(info)
        }
        Err(error) => {
            // Keep retries from resuming onto known-bad bytes.
            let _ = fs::remove_file(part);
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Release discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub filename: String,
}

fn discover_release(fetcher: &dyn Fetcher, release_api: &str) -> Result<Release, InstallError> {
    let response = fetcher
        .get(release_api, None)
        .map_err(|error| InstallError::Network {
            url: release_api.to_owned(),
            reason: error.to_string(),
        })?;

    if response.status != 200 {
        return Err(InstallError::HttpStatus {
            url: release_api.to_owned(),
            status: response.status,
        });
    }

    let mut body = String::new();
    response
        .body
        .take(4 * 1024 * 1024)
        .read_to_string(&mut body)
        .map_err(|error| InstallError::Protocol {
            url: release_api.to_owned(),
            reason: error.to_string(),
        })?;

    let value: Value = serde_json::from_str(&body).map_err(|error| InstallError::Protocol {
        url: release_api.to_owned(),
        reason: format!("发布信息不是合法 JSON：{error}"),
    })?;

    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| InstallError::Protocol {
            url: release_api.to_owned(),
            reason: "发布信息缺少 assets 数组".to_owned(),
        })?;

    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(version) = name
            .strip_prefix("MAA-")
            .and_then(|rest| rest.strip_suffix(ASSET_SUFFIX))
        else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(Value::as_str) else {
            continue;
        };
        if name.contains('/') || name.contains('\\') || version.is_empty() {
            continue;
        }

        return Ok(Release {
            version: version.to_owned(),
            url: url.to_owned(),
            filename: name.to_owned(),
        });
    }

    Err(InstallError::Protocol {
        url: release_api.to_owned(),
        reason: format!("找不到 *{ASSET_SUFFIX} 资产"),
    })
}

// ---------------------------------------------------------------------------
// Archive verification and extraction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveInfo {
    pub uncompressed_bytes: u64,
}

/// Walk the gzip stream and the tar structure without trusting either.
fn verify_archive(path: &Path) -> Result<ArchiveInfo, InstallError> {
    let file = File::open(path).map_err(|source| InstallError::Io {
        action: "读取运行时包",
        path: path.to_path_buf(),
        source,
    })?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let entries = archive.entries().map_err(|error| corrupt(path, error))?;

    let mut uncompressed_bytes = 0u64;
    let mut has_library = false;
    let mut has_tasks = false;

    for entry in entries {
        let mut entry = entry.map_err(|error| corrupt(path, error))?;
        let entry_path = entry.path().map_err(|error| corrupt(path, error))?;
        let kind = entry.header().entry_type();
        let normalized = normalize_entry(&entry_path).ok_or_else(|| InstallError::UnsafeEntry {
            path: path.to_path_buf(),
            entry: entry_path.display().to_string(),
        })?;

        // The official package starts with a `./` directory entry for the
        // archive root. It carries no content and is not an escape.
        if normalized.as_os_str().is_empty() {
            io::copy(&mut entry, &mut io::sink()).map_err(|error| corrupt(path, error))?;
            continue;
        }

        if kind.is_file() {
            uncompressed_bytes = uncompressed_bytes
                .checked_add(entry.size())
                .ok_or_else(|| InstallError::CorruptArchive {
                    path: path.to_path_buf(),
                    reason: "解压后大小溢出".to_owned(),
                })?;
            if normalized == Path::new(maa::CORE_LIB_NAME) {
                has_library = true;
            }
        }
        if normalized == Path::new("resource/tasks") || normalized.starts_with("resource/tasks") {
            has_tasks = true;
        }

        // Draining every entry makes gzip verify its CRC and surfaces
        // truncated archives here, before anything is extracted.
        io::copy(&mut entry, &mut io::sink()).map_err(|error| corrupt(path, error))?;
    }

    if !has_library {
        return Err(InstallError::MissingContents {
            path: path.to_path_buf(),
            missing: maa::CORE_LIB_NAME,
        });
    }
    if !has_tasks {
        return Err(InstallError::MissingContents {
            path: path.to_path_buf(),
            missing: "resource/tasks",
        });
    }

    Ok(ArchiveInfo { uncompressed_bytes })
}

fn extract_archive(archive: &Path, parent: &Path) -> Result<tempfile::TempDir, InstallError> {
    let temporary = tempfile::Builder::new()
        .prefix(".maa4linux-install-")
        .tempdir_in(parent)
        .map_err(|source| InstallError::Io {
            action: "创建临时解压目录",
            path: parent.to_path_buf(),
            source,
        })?;

    let file = File::open(archive).map_err(|source| InstallError::Io {
        action: "读取运行时包",
        path: archive.to_path_buf(),
        source,
    })?;
    let mut tar = Archive::new(GzDecoder::new(file));
    tar.set_preserve_permissions(true);

    let entries = tar.entries().map_err(|error| corrupt(archive, error))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| corrupt(archive, error))?;
        let entry_path = entry
            .path()
            .map_err(|error| corrupt(archive, error))?
            .to_path_buf();
        let normalized = normalize_entry(&entry_path).ok_or_else(|| InstallError::UnsafeEntry {
            path: archive.to_path_buf(),
            entry: entry_path.display().to_string(),
        })?;

        // The `./` archive-root entry has nothing to extract.
        if normalized.as_os_str().is_empty() {
            continue;
        }

        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink() || kind.is_hard_link()) {
            return Err(InstallError::UnsafeEntry {
                path: archive.to_path_buf(),
                entry: entry_path.display().to_string(),
            });
        }

        let unpacked = entry
            .unpack_in(temporary.path())
            .map_err(|source| InstallError::Io {
                action: "解压运行时",
                path: temporary.path().join(&normalized),
                source,
            })?;
        if !unpacked {
            return Err(InstallError::UnsafeEntry {
                path: archive.to_path_buf(),
                entry: entry_path.display().to_string(),
            });
        }
    }

    Ok(temporary)
}

fn corrupt(path: &Path, error: impl std::fmt::Display) -> InstallError {
    InstallError::CorruptArchive {
        path: path.to_path_buf(),
        reason: error.to_string(),
    }
}

/// Reject absolute paths, `..`, and empty paths before unpacking.
///
/// A path made only of `.` components (the official package's `./` root
/// entry) normalizes to an empty path; callers skip it.
fn normalize_entry(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    let mut saw_component = false;
    for component in path.components() {
        saw_component = true;
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    saw_component.then_some(normalized)
}

// ---------------------------------------------------------------------------
// Layout, metadata and atomic swap
// ---------------------------------------------------------------------------

fn runtime_is_usable(root: &Path) -> bool {
    core_lib_in(root).is_some() && resource_root_in(root).is_some()
}

fn installed_version(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(".installed.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn write_metadata(root: &Path, version: &str, source: &str) -> Result<(), InstallError> {
    let document = serde_json::json!({
        "version": version,
        "source": source,
        "installed_at": utc_now(),
    });
    let mut text =
        serde_json::to_string_pretty(&document).map_err(|error| InstallError::Protocol {
            url: source.to_owned(),
            reason: format!("无法序列化安装信息：{error}"),
        })?;
    text.push('\n');
    let path = root.join(".installed.json");
    fs::write(&path, text).map_err(|source| InstallError::Io {
        action: "写入安装信息",
        path,
        source,
    })
}

/// Rename `prepared` over `target`, keeping the old runtime until the new
/// directory is in place. A failed second rename restores the old runtime.
fn commit_runtime(target: &Path, prepared: &Path) -> Result<(), InstallError> {
    let parent = ensure_parent(target)?;
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "runtime".to_owned());
    let backup = unique_path(&parent, &format!(".{name}.old"));
    let had_old = fs::symlink_metadata(target).is_ok();

    if had_old {
        fs::rename(target, &backup).map_err(|source| InstallError::Io {
            action: "移开旧运行时",
            path: target.to_path_buf(),
            source,
        })?;
    }

    if let Err(source) = fs::rename(prepared, target) {
        if had_old {
            let _ = fs::rename(&backup, target);
        }
        return Err(InstallError::Io {
            action: "切换到新运行时",
            path: target.to_path_buf(),
            source,
        });
    }

    if had_old {
        remove_path(&backup);
    }
    Ok(())
}

fn remove_path(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}

fn ensure_parent(target: &Path) -> Result<PathBuf, InstallError> {
    let parent = target.parent().ok_or_else(|| InstallError::InvalidRoot {
        path: target.to_path_buf(),
    })?;
    create_dir_all(parent, "创建运行时父目录")?;
    Ok(parent.to_path_buf())
}

fn create_dir_all(path: &Path, action: &'static str) -> Result<(), InstallError> {
    fs::create_dir_all(path).map_err(|source| InstallError::Io {
        action,
        path: path.to_path_buf(),
        source,
    })
}

fn ensure_space(
    disk: &dyn DiskSpace,
    path: &Path,
    needed: u64,
    purpose: &'static str,
) -> Result<(), InstallError> {
    let available = disk.available(path).map_err(|source| InstallError::Io {
        action: "检查磁盘空间",
        path: path.to_path_buf(),
        source,
    })?;
    let needed = needed.saturating_add(SPACE_MARGIN.min(needed / 10));
    if available < needed {
        return Err(InstallError::InsufficientSpace {
            purpose,
            path: path.to_path_buf(),
            needed,
            available,
        });
    }
    Ok(())
}

fn unique_path(parent: &Path, prefix: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    parent.join(format!("{prefix}-{}-{stamp}", std::process::id()))
}

fn file_len(path: &Path) -> Option<u64> {
    fs::metadata(path).ok().map(|metadata| metadata.len())
}

fn truncate_file(path: &Path) -> Result<(), InstallError> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|source| InstallError::Io {
            action: "清空未完成的下载",
            path: path.to_path_buf(),
            source,
        })?;
    drop(file);
    Ok(())
}

fn file_source(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// `MAA-v6.23.3-linux-x86_64.tar.gz` -> `v6.23.3`.
pub fn version_from_filename(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let version = name.strip_prefix("MAA-")?.strip_suffix(ASSET_SUFFIX)?;
    (!version.is_empty()).then(|| version.to_owned())
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(crate) fn utc_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    format_utc_seconds(seconds)
}

fn format_utc_seconds(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3_600,
        (time % 3_600) / 60,
        time % 60
    )
}

/// Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = (shifted - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (year + i64::from(month <= 2), month, day)
}

// ---------------------------------------------------------------------------
// Progress
// ---------------------------------------------------------------------------

struct Progress {
    done: u64,
    total: Option<u64>,
    enabled: bool,
    last_draw: Instant,
}

impl Progress {
    fn new(done: u64, total: Option<u64>) -> Self {
        Self {
            done,
            total,
            enabled: io::stderr().is_terminal(),
            last_draw: Instant::now() - Duration::from_secs(1),
        }
    }

    fn advance(&mut self, bytes: u64) {
        self.done += bytes;
        if self.enabled && self.last_draw.elapsed() >= Duration::from_millis(200) {
            self.draw();
            self.last_draw = Instant::now();
        }
    }

    fn draw(&self) {
        match self.total {
            Some(total) if total > 0 => {
                let percent = (self.done.saturating_mul(100) / total).min(100);
                eprint!(
                    "\r下载中 {} / {} ({}%)   ",
                    human_bytes(self.done),
                    human_bytes(total),
                    percent
                );
            }
            _ => eprint!("\r已下载 {}   ", human_bytes(self.done)),
        }
        let _ = io::stderr().flush();
    }

    fn finish(&mut self) {
        if self.enabled {
            self.draw();
            eprintln!();
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("下载失败：{url} 返回 HTTP {status}")]
    HttpStatus { url: String, status: u16 },

    #[error("下载失败：{url} {reason}")]
    Network { url: String, reason: String },

    #[error("{url} 的响应不符合预期：{reason}")]
    Protocol { url: String, reason: String },

    #[error(
        "下载中断：{reason}；已保留 {}（{} 字节）",
        .part.display(),
        .downloaded
    )]
    Interrupted {
        part: PathBuf,
        downloaded: u64,
        reason: String,
    },

    #[error("磁盘空间不足（{purpose}）：需要 {}，{} 只剩 {}", human_bytes(*.needed), .path.display(), human_bytes(*.available))]
    InsufficientSpace {
        purpose: &'static str,
        path: PathBuf,
        needed: u64,
        available: u64,
    },

    #[error("运行时包 {} 损坏：{reason}", .path.display())]
    CorruptArchive { path: PathBuf, reason: String },

    #[error("运行时包 {} 缺少 {missing}；这不是官方 Linux 发布包？", .path.display())]
    MissingContents {
        path: PathBuf,
        missing: &'static str,
    },

    #[error("运行时包 {} 含有不安全的路径 `{entry}`，已拒绝安装", .path.display())]
    UnsafeEntry { path: PathBuf, entry: String },

    #[error("{} 不是可接管的 MAA 目录：缺少 {missing}", .path.display())]
    NotARuntime {
        path: PathBuf,
        missing: &'static str,
    },

    #[error("MaaCore 在 {} 无法加载或读取版本：{reason}", .path.display())]
    CoreProbe {
        path: PathBuf,
        reason: String,
        /// The core came from an archive (download or `--from *.tar.gz`), so a
        /// failure means the package is unusable (exit 4). A directory is a
        /// local runtime problem (exit 3).
        archive: bool,
    },

    #[error("找不到 {}；请传入一个目录或 .tar.gz 文件", .path.display())]
    FromMissing { path: PathBuf },

    #[error("运行时目录 {} 没有父目录，无法原子安装", .path.display())]
    InvalidRoot { path: PathBuf },

    #[error("{action}失败：{}：{source}", .path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl InstallError {
    /// `3` for an unusable local runtime, `4` for a download or archive that
    /// could not be turned into one.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::HttpStatus { .. }
            | Self::Network { .. }
            | Self::Interrupted { .. }
            | Self::InsufficientSpace { .. }
            | Self::Protocol { .. }
            | Self::CorruptArchive { .. }
            | Self::MissingContents { .. }
            | Self::UnsafeEntry { .. } => 4,
            Self::CoreProbe { archive: true, .. } => 4,
            Self::NotARuntime { .. }
            | Self::CoreProbe { archive: false, .. }
            | Self::FromMissing { .. }
            | Self::InvalidRoot { .. }
            | Self::Io { .. } => 3,
        }
    }

    pub fn next_step(&self) -> String {
        match self {
            Self::HttpStatus { status: 404, .. } => {
                "确认该上游版本仍存在（或代理是否拦截），也可用 `--from <已有 MAA 目录>` 跳过下载"
                    .to_owned()
            }
            Self::HttpStatus { .. } => {
                "稍后重试；或检查网络/代理，用 `--from <已有 MAA 目录>` 跳过下载".to_owned()
            }
            Self::Network { .. } | Self::Interrupted { .. } => {
                "检查网络/代理后重跑同一条命令，会从下载断点续传".to_owned()
            }
            Self::InsufficientSpace {
                path,
                needed,
                available,
                ..
            } => format!(
                "清理 {} 至少 {} 后重试（当前可用 {}）",
                path.display(),
                human_bytes(needed.saturating_sub(*available)),
                human_bytes(*available)
            ),
            Self::CorruptArchive { path, .. } => {
                format!(
                    "删除 {} 后重试；若仍失败，上游发布包可能有问题",
                    path.display()
                )
            }
            Self::MissingContents { .. } | Self::UnsafeEntry { .. } => {
                "使用官方 `MAA-v<版本>-linux-x86_64.tar.gz`，或用 `--from <已有 MAA 目录>`"
                    .to_owned()
            }
            Self::NotARuntime { .. } | Self::FromMissing { .. } => {
                "传入包含 `libMaaCore.so` 与 `resource/tasks` 的 MAA 目录，或一个官方 `.tar.gz`"
                    .to_owned()
            }
            Self::CoreProbe { archive: true, .. } => {
                "删除下载的包后重试；若仍失败，上游发布包可能有问题".to_owned()
            }
            Self::CoreProbe { archive: false, .. } => {
                "确认该目录能在本机加载 MaaCore（缺共享库时先补齐依赖）".to_owned()
            }
            Self::Protocol { .. } => {
                "检查网络/代理后重试；也可用 `--from` 指向本地已有的 MAA 运行时".to_owned()
            }
            Self::InvalidRoot { .. } | Self::Io { .. } => "检查目录权限与剩余空间后重试".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::sync::Mutex;

    use super::*;

    fn layout_at(base: &Path) -> RuntimeLayout {
        RuntimeLayout {
            config_path: base.join("config.json"),
            data_root: base.join("data"),
            runtime_root: base.join("data").join("runtime"),
        }
    }

    fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (path, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, path, Cursor::new(data))
                .expect("append fixture entry");
        }
        builder
            .into_inner()
            .expect("gzip writer")
            .finish()
            .expect("gzip")
    }

    fn write_package(path: &Path, files: &[(&str, &[u8])]) {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent");
        fs::write(path, tar_gz(files)).expect("write package");
    }

    fn create_runtime(root: &Path) {
        fs::create_dir_all(root.join("lib")).expect("lib");
        fs::write(root.join("lib").join(maa::CORE_LIB_NAME), b"fake core").expect("lib");
        fs::create_dir_all(root.join("resource").join("tasks")).expect("tasks");
    }

    struct FixedDisk(u64);

    impl DiskSpace for FixedDisk {
        fn available(&self, _path: &Path) -> io::Result<u64> {
            Ok(self.0)
        }
    }

    struct NoLoader;

    impl CoreLoader for NoLoader {
        fn load_version(&self, _lib: &Path) -> Result<String, String> {
            Err("fixture core cannot be loaded".to_owned())
        }
    }

    struct FixedLoader(Option<&'static str>);

    impl CoreLoader for FixedLoader {
        fn load_version(&self, _lib: &Path) -> Result<String, String> {
            self.0
                .map(str::to_owned)
                .ok_or_else(|| "fixture core cannot be loaded".to_owned())
        }
    }

    struct PanicReader;

    impl Read for PanicReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            panic!("the body must not be read when disk space is missing");
        }
    }

    struct ScriptedFetcher {
        responses: Mutex<VecDeque<HttpResponse>>,
        calls: Mutex<Vec<(String, Option<u64>)>>,
    }

    impl ScriptedFetcher {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, Option<u64>)> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl Fetcher for ScriptedFetcher {
        fn get(&self, url: &str, range_start: Option<u64>) -> Result<HttpResponse, FetchError> {
            self.calls
                .lock()
                .expect("calls")
                .push((url.to_owned(), range_start));
            Ok(self
                .responses
                .lock()
                .expect("responses")
                .pop_front()
                .expect("scripted response"))
        }
    }

    fn response(status: u16, body: Vec<u8>) -> HttpResponse {
        HttpResponse {
            status,
            content_length: Some(body.len() as u64),
            content_range: None,
            body: Box::new(Cursor::new(body)),
        }
    }

    fn release_response(url: &str) -> HttpResponse {
        let document = serde_json::json!({
            "tag_name": "v1.2.3",
            "assets": [{
                "name": "MAA-v1.2.3-linux-x86_64.tar.gz",
                "browser_download_url": url
            }]
        });
        response(200, document.to_string().into_bytes())
    }

    #[test]
    fn utc_timestamps_are_rfc3339() {
        assert_eq!(format_utc_seconds(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_seconds(1_000_000_000), "2001-09-09T01:46:40Z");
    }

    #[test]
    fn asset_filenames_yield_the_version() {
        assert_eq!(
            version_from_filename(Path::new("MAA-v6.23.3-linux-x86_64.tar.gz")),
            Some("v6.23.3".to_owned())
        );
        assert_eq!(version_from_filename(Path::new("maa.tar.gz")), None);
    }

    #[test]
    fn content_ranges_are_parsed() {
        assert_eq!(
            parse_content_range("bytes 100-199/200"),
            Some(ContentRange {
                start: Some(100),
                end: Some(199),
                total: Some(200)
            })
        );
        assert_eq!(
            parse_content_range("bytes */200"),
            Some(ContentRange {
                start: None,
                end: None,
                total: Some(200)
            })
        );
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }

    #[test]
    fn a_minimal_package_is_accepted_and_measured() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        write_package(
            &package,
            &[
                ("libMaaCore.so", b"core"),
                ("resource/tasks/tasks.json", b"{\"tasks\":[]}"),
            ],
        );

        let info = verify_archive(&package).expect("valid package");
        assert_eq!(info.uncompressed_bytes, 4 + 12);
    }

    #[test]
    fn the_official_dot_slash_root_entry_is_accepted() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        let mut tar = raw_tar_member("./", b"", b'5');
        tar.extend(raw_tar_entry("./libMaaCore.so", b"core"));
        tar.extend(raw_tar_entry("./resource/tasks/tasks.json", b"{}"));
        tar.extend_from_slice(&[0u8; 1024]);
        fs::write(&package, gzip(&tar)).expect("write package");

        let info = verify_archive(&package).expect("official package layout");
        assert_eq!(info.uncompressed_bytes, 4 + 2);
    }

    #[test]
    fn corrupt_gzip_is_rejected() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("broken.tar.gz");
        fs::write(&package, b"this is not gzip").expect("write");

        let error = verify_archive(&package).expect_err("must reject");
        assert!(matches!(error, InstallError::CorruptArchive { .. }));
        assert_eq!(error.exit_code(), 4);
        assert!(error.next_step().contains("删除"));
    }

    #[test]
    fn a_package_without_the_core_library_is_rejected() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        write_package(&package, &[("resource/tasks/tasks.json", b"{}")]);

        let error = verify_archive(&package).expect_err("must reject");
        assert!(matches!(
            error,
            InstallError::MissingContents {
                missing: "libMaaCore.so",
                ..
            }
        ));
        assert!(error.to_string().contains("libMaaCore.so"));
    }

    #[test]
    fn a_package_without_tasks_is_rejected() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        write_package(&package, &[("libMaaCore.so", b"core")]);

        let error = verify_archive(&package).expect_err("must reject");
        assert!(matches!(error, InstallError::MissingContents { .. }));
        assert!(error.to_string().contains("resource/tasks"));
    }

    /// The tar crate refuses to *write* `..` paths, so build raw headers for
    /// the traversal case.
    fn raw_tar_entry(name: &str, data: &[u8]) -> Vec<u8> {
        raw_tar_member(name, data, b'0')
    }

    fn raw_tar_member(name: &str, data: &[u8], kind: u8) -> Vec<u8> {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = kind;
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());

        let mut entry = header.to_vec();
        entry.extend_from_slice(data);
        entry.resize(entry.len().div_ceil(512) * 512, 0);
        entry
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).expect("gzip");
        encoder.finish().expect("gzip")
    }

    #[test]
    fn path_traversal_in_a_package_is_rejected() {
        let directory = tempfile::tempdir().expect("tempdir");
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        let mut tar = raw_tar_entry("libMaaCore.so", b"core");
        tar.extend(raw_tar_entry("resource/tasks/tasks.json", b"{}"));
        tar.extend(raw_tar_entry("../escaped", b"nope"));
        tar.extend_from_slice(&[0u8; 1024]);
        fs::write(&package, gzip(&tar)).expect("write package");

        let error = verify_archive(&package).expect_err("must reject");
        assert!(matches!(error, InstallError::UnsafeEntry { .. }));
        assert!(error.to_string().contains("../escaped"));
    }

    #[test]
    fn disk_space_is_checked_before_the_body_is_read() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        let asset_url = "http://fixture.invalid/MAA-v1.2.3-linux-x86_64.tar.gz";
        let fetcher = ScriptedFetcher::new(vec![
            release_response(asset_url),
            HttpResponse {
                status: 200,
                content_length: Some(256 * 1024 * 1024),
                content_range: None,
                body: Box::new(PanicReader),
            },
        ]);

        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(1024 * 1024),
            loader: &NoLoader,
        };
        let error = installer
            .install(
                &layout,
                &Options::default(),
                "http://fixture.invalid/releases/latest",
            )
            .expect_err("must fail before reading the body");

        assert!(matches!(
            error,
            InstallError::InsufficientSpace {
                purpose: "下载运行时",
                ..
            }
        ));
        assert_eq!(error.exit_code(), 4);
        assert!(error.to_string().contains("需要"), "{error}");
        assert_eq!(fetcher.calls().len(), 2);
    }

    #[test]
    fn an_existing_runtime_is_skipped_without_network_access() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        create_runtime(&layout.runtime_root);
        fs::write(
            layout.runtime_root.join(".installed.json"),
            r#"{"version":"v6.23.3"}"#,
        )
        .expect("metadata");

        let fetcher = ScriptedFetcher::new(Vec::new());
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &NoLoader,
        };
        let outcome = installer
            .install(
                &layout,
                &Options::default(),
                "http://fixture.invalid/latest",
            )
            .expect("skip");

        assert_eq!(
            outcome,
            Outcome::Skipped {
                version: Some("v6.23.3".to_owned())
            }
        );
        assert!(message(&outcome).contains("已存在 v6.23.3，跳过"));
        assert!(fetcher.calls().is_empty());
    }

    #[test]
    fn an_existing_directory_can_be_taken_over_with_a_symlink() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        let source = directory.path().join("existing-maa");
        create_runtime(&source);
        fs::write(source.join(".installed.json"), r#"{"version":"v9.9.9"}"#).expect("metadata");

        let fetcher = ScriptedFetcher::new(Vec::new());
        let loader = FixedLoader(Some("v9.9.9"));
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &loader,
        };
        let options = Options {
            force: true,
            from: Some(source.clone()),
        };
        let outcome = installer
            .install(&layout, &options, "http://fixture.invalid/latest")
            .expect("take over");

        let method = match &outcome {
            Outcome::Installed { method, .. } => *method,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(method, Method::LinkedDirectory);
        let link = fs::symlink_metadata(&layout.runtime_root).expect("symlink");
        assert!(link.file_type().is_symlink());
        assert_eq!(
            fs::canonicalize(&layout.runtime_root).expect("resolve"),
            fs::canonicalize(&source).expect("resolve source")
        );
        assert!(fetcher.calls().is_empty());

        let metadata: Value = serde_json::from_str(
            &fs::read_to_string(source.join(".installed.json")).expect("metadata"),
        )
        .expect("json");
        assert_eq!(metadata["version"], "v9.9.9");
        assert!(metadata["installed_at"].as_str().is_some());
    }

    #[test]
    fn directory_takeover_probes_the_core_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        let source = directory.path().join("existing-maa");
        create_runtime(&source);

        let fetcher = ScriptedFetcher::new(Vec::new());
        let loader = FixedLoader(Some("v6.23.3"));
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &loader,
        };
        let options = Options {
            force: false,
            from: Some(source.clone()),
        };
        let outcome = installer
            .install(&layout, &options, "http://fixture.invalid/latest")
            .expect("take over");

        let version = match &outcome {
            Outcome::Installed { version, .. } => version,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(version, "v6.23.3");
        let metadata: Value = serde_json::from_str(
            &fs::read_to_string(source.join(".installed.json")).expect("metadata"),
        )
        .expect("json");
        assert_eq!(metadata["version"], "v6.23.3");
    }

    #[test]
    fn a_local_archive_is_probed_and_records_the_core_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        write_package(
            &package,
            &[
                ("libMaaCore.so", b"core"),
                ("resource/tasks/tasks.json", b"{}"),
            ],
        );

        let fetcher = ScriptedFetcher::new(Vec::new());
        let loader = FixedLoader(Some("v6.23.3"));
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &loader,
        };
        let options = Options {
            force: false,
            from: Some(package),
        };
        let outcome = installer
            .install(&layout, &options, "http://fixture.invalid/latest")
            .expect("install");

        let version = match &outcome {
            Outcome::Installed { version, .. } => version,
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(version, "v6.23.3");
        let metadata: Value = serde_json::from_str(
            &fs::read_to_string(layout.runtime_root.join(".installed.json")).expect("metadata"),
        )
        .expect("json");
        assert_eq!(metadata["version"], "v6.23.3");
    }

    #[test]
    fn a_core_that_cannot_be_probed_is_not_installed() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        let package = directory.path().join("MAA-v1.2.3-linux-x86_64.tar.gz");
        write_package(
            &package,
            &[
                ("libMaaCore.so", b"core"),
                ("resource/tasks/tasks.json", b"{}"),
            ],
        );

        let fetcher = ScriptedFetcher::new(Vec::new());
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &NoLoader,
        };
        let options = Options {
            force: false,
            from: Some(package),
        };
        let error = installer
            .install(&layout, &options, "http://fixture.invalid/latest")
            .expect_err("the package cannot be verified");

        assert!(matches!(
            error,
            InstallError::CoreProbe { archive: true, .. }
        ));
        assert_eq!(error.exit_code(), 4);
        assert!(!layout.runtime_root.exists());
    }

    #[test]
    fn skip_uses_the_core_version_when_metadata_says_unknown() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        create_runtime(&layout.runtime_root);
        fs::write(
            layout.runtime_root.join(".installed.json"),
            r#"{"version":"unknown"}"#,
        )
        .expect("metadata");

        let fetcher = ScriptedFetcher::new(Vec::new());
        let loader = FixedLoader(Some("v6.23.3"));
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &loader,
        };
        let outcome = installer
            .install(
                &layout,
                &Options::default(),
                "http://fixture.invalid/latest",
            )
            .expect("skip");

        assert_eq!(
            outcome,
            Outcome::Skipped {
                version: Some("v6.23.3".to_owned())
            }
        );
        assert!(message(&outcome).contains("已存在 v6.23.3，跳过"));
        assert!(fetcher.calls().is_empty());
    }

    #[test]
    fn a_failed_install_keeps_the_old_runtime_and_leaves_no_temp_directory() {
        let directory = tempfile::tempdir().expect("tempdir");
        let layout = layout_at(directory.path());
        create_runtime(&layout.runtime_root);
        fs::write(
            layout.runtime_root.join(".installed.json"),
            r#"{"version":"v0.0.1"}"#,
        )
        .expect("metadata");
        let old_library =
            fs::read(layout.runtime_root.join("lib").join(maa::CORE_LIB_NAME)).expect("old lib");

        let broken = directory.path().join("MAA-v9.9.9-linux-x86_64.tar.gz");
        fs::write(&broken, b"not a package").expect("broken package");

        let fetcher = ScriptedFetcher::new(Vec::new());
        let installer = Installer {
            fetcher: &fetcher,
            disk: &FixedDisk(u64::MAX),
            loader: &NoLoader,
        };
        let options = Options {
            force: true,
            from: Some(broken),
        };
        installer
            .install(&layout, &options, "http://fixture.invalid/latest")
            .expect_err("must reject the broken package");

        assert_eq!(
            fs::read(layout.runtime_root.join("lib").join(maa::CORE_LIB_NAME)).expect("old lib"),
            old_library
        );
        assert!(layout.runtime_root.join("resource").join("tasks").is_dir());
        assert!(
            fs::read_to_string(layout.runtime_root.join(".installed.json"))
                .expect("metadata")
                .contains("v0.0.1")
        );

        let leftovers: Vec<_> = fs::read_dir(layout.data_root.as_path())
            .expect("data root")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".maa4linux-")
            })
            .collect();
        assert!(leftovers.is_empty(), "temp entries: {leftovers:?}");
    }
}
