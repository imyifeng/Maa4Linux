mod cli;
mod config;
mod connect;
mod events;
mod launch;
mod logs;
mod paths;
mod run;
mod runtime;
mod signals;
mod state;
mod stop;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use config::{Config, ConfigLoadError};
use paths::{Env, PathError, RuntimeLayout};
use runtime::install::{self, InstallError};
use runtime::{RealCoreLoader, RuntimeError};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    match run(args) {
        Ok(code) => ExitCode::from(code),
        Err(AppError::Interrupted) => {
            eprintln!("用户中断");
            ExitCode::from(130)
        }
        Err(error) => {
            eprintln!("error: {error}");
            if let Some(next_step) = error.next_step() {
                eprintln!("next: {next_step}");
            }
            ExitCode::from(error.exit_code())
        }
    }
}

fn run(args: Vec<String>) -> Result<u8, AppError> {
    match cli::parse(args)? {
        cli::Command::Help => {
            print!("{}", cli::USAGE);
            Ok(0)
        }
        cli::Command::RuntimeInfo { json } => {
            let env = Env::from_process();
            let config_path = env.config_path()?;
            let config = Config::load(&config_path).map_err(|source| AppError::Config {
                path: config_path.clone(),
                source,
            })?;
            let layout = RuntimeLayout::resolve(&config, &env)?;
            let report = runtime::inspect(&layout, &RealCoreLoader)?;

            if json {
                println!("{}", runtime::json(&report));
            } else {
                print!("{}", runtime::human(&report));
            }
            Ok(0)
        }
        cli::Command::RuntimeInstall { force, from } => {
            let env = Env::from_process();
            let config_path = env.config_path()?;
            let config = Config::load(&config_path).map_err(|source| AppError::Config {
                path: config_path.clone(),
                source,
            })?;
            let layout = RuntimeLayout::resolve(&config, &env)?;
            let options = install::Options {
                force,
                from: from.map(PathBuf::from),
            };
            let release_api = env
                .release_api
                .as_deref()
                .unwrap_or(install::DEFAULT_RELEASE_API);

            let fetcher = install::HttpFetcher::new();
            let loader = RealCoreLoader;
            let installer = install::Installer {
                fetcher: &fetcher,
                disk: &install::SystemDisk,
                loader: &loader,
            };
            let outcome = installer.install(&layout, &options, release_api)?;
            print!("{}", install::message(&outcome));
            Ok(0)
        }
        cli::Command::Connect(args) => connect::run(args),
        cli::Command::Run(args) => run::run(args),
        cli::Command::Stop => stop::run(),
        cli::Command::Logs(args) => {
            logs::run(args)?;
            Ok(0)
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum AppError {
    #[error("{0}")]
    Cli(#[from] cli::CliError),

    #[error("cannot resolve paths: {0}")]
    Paths(#[from] PathError),

    #[error("invalid config at {}: {source}", .path.display())]
    Config {
        path: PathBuf,
        #[source]
        source: ConfigLoadError,
    },

    #[error("{0}")]
    Runtime(#[from] RuntimeError),

    #[error("{0}")]
    Connect(#[from] maa::ConnectFailure),

    #[error("{0}")]
    Capture(#[from] maa::CaptureError),

    #[error("core initialization failed: {0}")]
    Init(String),

    #[error("invalid task parameters: {reason}")]
    InvalidTask { reason: String },

    #[error("任务失败: {detail}")]
    TaskFailed { detail: String },

    #[error("captured data is not a valid PNG")]
    InvalidScreenshot,

    #[error("用户中断")]
    Interrupted,

    #[error("cannot write events: {0}")]
    Events(#[source] std::io::Error),

    #[error("cannot read log {}: {source}", path.display())]
    Log {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("log file {} does not exist yet", path.display())]
    LogMissing { path: PathBuf },

    #[error("cannot write screenshot to {}: {source}", path.display())]
    Screenshot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{0}")]
    Install(#[from] InstallError),

    #[error("cannot read or write run state {}: {source}", path.display())]
    State {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("{detail}")]
    Stop { detail: String },
}

impl AppError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Cli(_) | Self::Paths(_) | Self::Config { .. } | Self::InvalidTask { .. } => 2,
            Self::Runtime(_) | Self::Init(_) | Self::Log { .. } | Self::LogMissing { .. } => 3,
            Self::Install(error) => error.exit_code(),
            Self::State { .. } | Self::Stop { .. } => 2,
            Self::Connect(_)
            | Self::Capture(_)
            | Self::InvalidScreenshot
            | Self::Screenshot { .. } => 5,
            Self::TaskFailed { .. } => 6,
            Self::Interrupted => 130,
            Self::Events(_) => 2,
        }
    }

    fn next_step(&self) -> Option<String> {
        match self {
            Self::Cli(error) => Some(error.next_step().to_owned()),
            Self::Paths(_) => {
                Some("set HOME (or XDG_CONFIG_HOME and XDG_DATA_HOME) and retry".to_owned())
            }
            Self::Config { .. } => {
                Some("fix the field named above, or delete the file to use defaults".to_owned())
            }
            Self::Runtime(error) => Some(error.next_step().to_owned()),
            Self::Connect(error) => Some(error.next_step().to_owned()),
            Self::Capture(_) => {
                Some("check that the device is still connected and retry".to_owned())
            }
            Self::Init(_) => Some("run `maa4linux runtime info` to check the runtime".to_owned()),
            Self::InvalidTask { .. } => {
                Some("run `maa4linux run --help` for the task spec syntax".to_owned())
            }
            Self::TaskFailed { .. } => {
                Some("see the MaaCore log under <data>/user/debug/asst.log, then retry".to_owned())
            }
            Self::Interrupted => None,
            Self::InvalidScreenshot => {
                Some("retry; if it persists, check the MaaCore log".to_owned())
            }
            Self::Screenshot { .. } => Some("choose a writable path and retry".to_owned()),
            Self::Events(_) => Some("check that stdout is writable and retry".to_owned()),
            Self::LogMissing { .. } => {
                Some("run the core once (`connect` or `run`) so it creates asst.log".to_owned())
            }
            Self::Log { .. } => Some("check that the log file is readable".to_owned()),
            Self::Install(error) => Some(error.next_step()),
            Self::State { .. } => {
                Some("check that the data directory is writable and retry".to_owned())
            }
            Self::Stop { .. } => {
                Some("check `maa4linux run` in the other terminal and retry".to_owned())
            }
        }
    }
}
