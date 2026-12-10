//! Command-line parsing. `runtime info`, `runtime install`, `connect`, `run`,
//! `stop` and `logs` exist today.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use maa::TaskSpec;

use crate::config::TouchMode;

pub const USAGE: &str = "\
maa4linux — MaaCore runtime and task CLI

Usage:
  maa4linux runtime info [--json]
  maa4linux runtime install [--force] [--from <目录|tar.gz>]
  maa4linux connect [--follow [--json]] [options]
  maa4linux run --task <spec> [--task <spec>]... [options]
  maa4linux stop
  maa4linux logs [-f|--follow] [--json]

Commands:
  runtime info     Show the resolved runtime directory and the MaaCore version
  runtime install  Download and verify a runtime, or take over an existing one
  connect          Connect to a device and optionally save one screenshot
  run              Connect, append the given tasks and follow the task chain
  stop             Ask a running `run` to stop (SIGTERM, same path as Ctrl-C)
  logs             Print or follow <data>/user/debug/asst.log

Run task spec:
  StartUp
  StartUp{client_type=\"Official\",account_name=\"doctor\"}
  Fight{stage=\"1-7\",times=6,medicine=1,series=6}
  Fight fields: stage, times, medicine, stone, series, client_type
                 series is the auto-battle count (代理指挥, -1..10)

Connect / run options:
  --address <serial|host:port>   Device address (alias: --serial)
  --adb-path <path>              adb executable (default: connection.adb_path)
  --config <name>                MaaCore connection config (default: General)
  --touch-mode <mode>            maatouch, minitouch or adb (default: maatouch)
  --timeout <seconds>            Connect timeout (default: 30)
  --screencap <file>             Save one PNG frame after connecting (connect only)
  --follow                       Keep printing core events after connecting

Run options:
  --task <spec>                  Task to append; repeat for a task chain
  --json                         Print events and results as one JSON object per line

Log options:
  -f, --follow    Keep following the log as it grows
  --json          Print one JSON object per log line

Options:
  --json          One JSON object per line (runtime info, events, logs, run)
  --force         Reinstall even when the runtime already exists
  --from <path>   Use an existing MAA directory or a local .tar.gz package
  -h, --help      Show this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    RuntimeInfo { json: bool },
    RuntimeInstall { force: bool, from: Option<String> },
    Connect(ConnectArgs),
    Run(RunArgs),
    Stop,
    Logs(LogsArgs),
}

/// Raw `connect` flags; `None` means "take it from `config.json`".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectArgs {
    pub address: Option<String>,
    pub adb_path: Option<String>,
    pub config_name: Option<String>,
    pub touch_mode: Option<TouchMode>,
    pub timeout: Option<Duration>,
    pub screencap: Option<PathBuf>,
    pub follow: bool,
    pub json: bool,
}

/// `run` flags: a task chain plus the same connection overrides as `connect`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunArgs {
    pub tasks: Vec<TaskSpec>,
    pub address: Option<String>,
    pub adb_path: Option<String>,
    pub config_name: Option<String>,
    pub touch_mode: Option<TouchMode>,
    pub timeout: Option<Duration>,
    pub json: bool,
}

/// `logs` flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogsArgs {
    pub follow: bool,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingCommand,
    MissingTask,
    UnknownCommand(String),
    UnexpectedArgument(String),
    MissingValue(String),
    InvalidValue {
        argument: String,
        expected: &'static str,
    },
    InvalidTaskSpec {
        reason: String,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => {
                write!(
                    f,
                    "missing command; expected `runtime info`, `runtime install`, `connect`, `run` or `logs`"
                )
            }
            Self::MissingTask => {
                write!(
                    f,
                    "missing task; pass at least one `--task StartUp` or `--task 'Fight{{stage=\"1-7\"}}'"
                )
            }
            Self::UnknownCommand(command) => write!(f, "unknown command: {command}"),
            Self::UnexpectedArgument(argument) => write!(f, "unexpected argument: {argument}"),
            Self::MissingValue(option) => write!(f, "missing value for {option}"),
            Self::InvalidValue { argument, expected } => {
                write!(f, "invalid value for {argument}: expected {expected}")
            }
            Self::InvalidTaskSpec { reason } => write!(f, "invalid --task: {reason}"),
        }
    }
}

impl std::error::Error for CliError {}

impl CliError {
    pub fn next_step(&self) -> &'static str {
        match self {
            Self::InvalidTaskSpec { .. } => "run `maa4linux run --help` for the task spec syntax",
            _ => "run `maa4linux --help` for usage",
        }
    }
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, CliError> {
    let mut args = args.into_iter();

    let Some(first) = args.next() else {
        return Err(CliError::MissingCommand);
    };

    match first.as_str() {
        "-h" | "--help" => {
            reject_extra(args)?;
            Ok(Command::Help)
        }
        "runtime" => parse_runtime(args),
        "connect" => parse_connect(args),
        "run" => parse_run(args),
        "stop" => {
            reject_extra(args)?;
            Ok(Command::Stop)
        }
        "logs" => parse_logs(args),
        other => Err(CliError::UnknownCommand(other.to_owned())),
    }
}

fn parse_runtime(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut args = args.into_iter();

    let Some(subcommand) = args.next() else {
        return Err(CliError::MissingCommand);
    };

    match subcommand.as_str() {
        "info" => parse_info(args),
        "install" => parse_install(args),
        other => Err(CliError::UnknownCommand(format!("runtime {other}"))),
    }
}

fn parse_info(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut json = false;
    for argument in args {
        match argument.as_str() {
            "--json" if !json => json = true,
            "-h" | "--help" => return Ok(Command::Help),
            _ => return Err(CliError::UnexpectedArgument(argument)),
        }
    }

    Ok(Command::RuntimeInfo { json })
}

fn parse_install(mut args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut force = false;
    let mut from = None;

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--force" if !force => force = true,
            "--from" => {
                if from.is_some() {
                    return Err(CliError::UnexpectedArgument(argument));
                }
                from = Some(take_value(&mut args, &argument)?);
            }
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                if let Some(value) = other.strip_prefix("--from=") {
                    if from.is_some() {
                        return Err(CliError::UnexpectedArgument(argument));
                    }
                    from = Some(value.to_owned());
                } else {
                    return Err(CliError::UnexpectedArgument(argument));
                }
            }
        }
    }

    Ok(Command::RuntimeInstall { force, from })
}

fn parse_connect(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut args = args.into_iter();
    let mut connect = ConnectArgs::default();

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--address" | "--serial" => {
                connect.address = Some(take_value(&mut args, &argument)?);
            }
            "--adb-path" => {
                connect.adb_path = Some(take_value(&mut args, &argument)?);
            }
            "--config" => {
                connect.config_name = Some(take_value(&mut args, &argument)?);
            }
            "--touch-mode" => {
                let value = take_value(&mut args, &argument)?;
                connect.touch_mode = Some(parse_touch_mode(&value)?);
            }
            "--timeout" => {
                let value = take_value(&mut args, &argument)?;
                let seconds = value
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or(CliError::InvalidValue {
                        argument: format!("--timeout {value}"),
                        expected: "a positive number of seconds",
                    })?;
                connect.timeout = Some(Duration::from_secs(seconds));
            }
            "--screencap" => {
                connect.screencap = Some(PathBuf::from(take_value(&mut args, &argument)?));
            }
            "--follow" if !connect.follow => connect.follow = true,
            "--json" if !connect.json => connect.json = true,
            "-h" | "--help" => return Ok(Command::Help),
            _ => return Err(CliError::UnexpectedArgument(argument)),
        }
    }

    if connect.json && !connect.follow {
        return Err(CliError::InvalidValue {
            argument: "--json".to_owned(),
            expected: "only valid together with --follow",
        });
    }

    Ok(Command::Connect(connect))
}

fn parse_run(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut args = args.into_iter();
    let mut run = RunArgs::default();

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--task" => {
                let value = take_value(&mut args, &argument)?;
                run.tasks.push(parse_task(&value)?);
            }
            "--address" | "--serial" => {
                run.address = Some(take_value(&mut args, &argument)?);
            }
            "--adb-path" => {
                run.adb_path = Some(take_value(&mut args, &argument)?);
            }
            "--config" => {
                run.config_name = Some(take_value(&mut args, &argument)?);
            }
            "--touch-mode" => {
                let value = take_value(&mut args, &argument)?;
                run.touch_mode = Some(parse_touch_mode(&value)?);
            }
            "--timeout" => {
                let value = take_value(&mut args, &argument)?;
                let seconds = value
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or(CliError::InvalidValue {
                        argument: format!("--timeout {value}"),
                        expected: "a positive number of seconds",
                    })?;
                run.timeout = Some(Duration::from_secs(seconds));
            }
            "--json" if !run.json => run.json = true,
            "-h" | "--help" => return Ok(Command::Help),
            other => {
                if let Some(value) = other.strip_prefix("--task=") {
                    run.tasks.push(parse_task(value)?);
                } else {
                    return Err(CliError::UnexpectedArgument(argument));
                }
            }
        }
    }

    if run.tasks.is_empty() {
        return Err(CliError::MissingTask);
    }

    Ok(Command::Run(run))
}

fn parse_task(value: &str) -> Result<TaskSpec, CliError> {
    TaskSpec::parse(value).map_err(|error| CliError::InvalidTaskSpec {
        reason: error.to_string(),
    })
}

fn parse_logs(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut logs = LogsArgs::default();

    for argument in args {
        match argument.as_str() {
            "-f" | "--follow" if !logs.follow => logs.follow = true,
            "--json" if !logs.json => logs.json = true,
            "-h" | "--help" => return Ok(Command::Help),
            _ => return Err(CliError::UnexpectedArgument(argument)),
        }
    }

    Ok(Command::Logs(logs))
}

fn take_value(args: &mut impl Iterator<Item = String>, argument: &str) -> Result<String, CliError> {
    args.next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CliError::MissingValue(argument.to_owned()))
}

fn parse_touch_mode(value: &str) -> Result<TouchMode, CliError> {
    match value {
        "maatouch" => Ok(TouchMode::Maatouch),
        "minitouch" => Ok(TouchMode::Minitouch),
        "adb" => Ok(TouchMode::Adb),
        _ => Err(CliError::InvalidValue {
            argument: format!("--touch-mode {value}"),
            expected: "one of maatouch, minitouch, adb",
        }),
    }
}

fn reject_extra(mut args: impl Iterator<Item = String>) -> Result<(), CliError> {
    match args.next() {
        Some(argument) => Err(CliError::UnexpectedArgument(argument)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command, CliError> {
        parse(args.iter().map(|argument| (*argument).to_owned()))
    }

    #[test]
    fn runtime_info_is_parsed() {
        assert_eq!(
            parse_args(&["runtime", "info"]),
            Ok(Command::RuntimeInfo { json: false })
        );
    }

    #[test]
    fn runtime_info_json_is_parsed() {
        assert_eq!(
            parse_args(&["runtime", "info", "--json"]),
            Ok(Command::RuntimeInfo { json: true })
        );
    }

    #[test]
    fn connect_without_flags_is_parsed() {
        assert_eq!(
            parse_args(&["connect"]),
            Ok(Command::Connect(ConnectArgs::default()))
        );
    }

    #[test]
    fn connect_flags_are_parsed() {
        assert_eq!(
            parse_args(&[
                "connect",
                "--address",
                "emulator-5554",
                "--adb-path",
                "/usr/bin/adb",
                "--config",
                "General",
                "--touch-mode",
                "adb",
                "--timeout",
                "12",
                "--screencap",
                "out.png",
            ]),
            Ok(Command::Connect(ConnectArgs {
                address: Some("emulator-5554".to_owned()),
                adb_path: Some("/usr/bin/adb".to_owned()),
                config_name: Some("General".to_owned()),
                touch_mode: Some(TouchMode::Adb),
                timeout: Some(Duration::from_secs(12)),
                screencap: Some(PathBuf::from("out.png")),
                follow: false,
                json: false,
            }))
        );
    }

    #[test]
    fn serial_is_an_alias_for_address() {
        let Command::Connect(connect) =
            parse_args(&["connect", "--serial", "emulator-5554"]).expect("valid connect")
        else {
            panic!("expected connect");
        };
        assert_eq!(connect.address.as_deref(), Some("emulator-5554"));
    }

    #[test]
    fn connect_rejects_missing_and_invalid_values() {
        assert!(matches!(
            parse_args(&["connect", "--address"]),
            Err(CliError::MissingValue(argument)) if argument == "--address"
        ));
        assert!(matches!(
            parse_args(&["connect", "--touch-mode", "bogus"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_args(&["connect", "--timeout", "0"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_args(&["connect", "--timeout", "soon"]),
            Err(CliError::InvalidValue { .. })
        ));
    }

    #[test]
    fn connect_follow_accepts_json() {
        assert_eq!(
            parse_args(&["connect", "--follow", "--json"]),
            Ok(Command::Connect(ConnectArgs {
                follow: true,
                json: true,
                ..ConnectArgs::default()
            }))
        );
        assert!(matches!(
            parse_args(&["connect", "--json"]),
            Err(CliError::InvalidValue { .. })
        ));
    }

    #[test]
    fn logs_flags_are_parsed() {
        assert_eq!(
            parse_args(&["logs"]),
            Ok(Command::Logs(LogsArgs::default()))
        );
        assert_eq!(
            parse_args(&["logs", "-f"]),
            Ok(Command::Logs(LogsArgs {
                follow: true,
                json: false
            }))
        );
        assert_eq!(
            parse_args(&["logs", "--follow", "--json"]),
            Ok(Command::Logs(LogsArgs {
                follow: true,
                json: true
            }))
        );
        assert_eq!(parse_args(&["logs", "--help"]), Ok(Command::Help));
        assert!(matches!(
            parse_args(&["logs", "--follow", "--follow"]),
            Err(CliError::UnexpectedArgument(_))
        ));
    }

    #[test]
    fn help_flag_is_parsed() {
        assert_eq!(parse_args(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_args(&["-h"]), Ok(Command::Help));
        assert_eq!(
            parse_args(&["runtime", "info", "--help"]),
            Ok(Command::Help)
        );
        assert_eq!(parse_args(&["connect", "--help"]), Ok(Command::Help));
    }

    #[test]
    fn runtime_install_is_parsed() {
        assert_eq!(
            parse_args(&["runtime", "install"]),
            Ok(Command::RuntimeInstall {
                force: false,
                from: None
            })
        );
        assert_eq!(
            parse_args(&["runtime", "install", "--force"]),
            Ok(Command::RuntimeInstall {
                force: true,
                from: None
            })
        );
        assert_eq!(
            parse_args(&["runtime", "install", "--from", "/opt/maa"]),
            Ok(Command::RuntimeInstall {
                force: false,
                from: Some("/opt/maa".to_owned())
            })
        );
        assert_eq!(
            parse_args(&["runtime", "install", "--force", "--from=/tmp/maa.tar.gz"]),
            Ok(Command::RuntimeInstall {
                force: true,
                from: Some("/tmp/maa.tar.gz".to_owned())
            })
        );
    }

    #[test]
    fn install_without_a_from_value_is_rejected() {
        assert_eq!(
            parse_args(&["runtime", "install", "--from"]),
            Err(CliError::MissingValue("--from".to_owned()))
        );
    }

    #[test]
    fn unknown_commands_are_rejected() {
        assert!(matches!(
            parse_args(&["runtime", "remove"]),
            Err(CliError::UnknownCommand(_))
        ));
        assert!(matches!(
            parse_args(&["install"]),
            Err(CliError::UnknownCommand(_))
        ));
    }

    #[test]
    fn unexpected_arguments_are_rejected() {
        assert!(matches!(
            parse_args(&["runtime", "info", "--yaml"]),
            Err(CliError::UnexpectedArgument(_))
        ));
        assert!(matches!(
            parse_args(&["runtime", "info", "--json", "--json"]),
            Err(CliError::UnexpectedArgument(_))
        ));
        assert!(matches!(
            parse_args(&["connect", "--yaml"]),
            Err(CliError::UnexpectedArgument(_))
        ));
    }

    #[test]
    fn run_parses_task_specs_and_connection_flags() {
        assert_eq!(
            parse_args(&[
                "run",
                "--task",
                "StartUp",
                "--task",
                "Fight{stage=\"1-7\",times=6}",
                "--address",
                "emulator-5554",
                "--timeout",
                "12",
                "--json",
            ]),
            Ok(Command::Run(RunArgs {
                tasks: vec![
                    TaskSpec::parse("StartUp").expect("startup"),
                    TaskSpec::parse("Fight{stage=\"1-7\",times=6}").expect("fight"),
                ],
                address: Some("emulator-5554".to_owned()),
                timeout: Some(Duration::from_secs(12)),
                json: true,
                ..RunArgs::default()
            }))
        );
    }

    #[test]
    fn run_accepts_task_equals_syntax() {
        let Command::Run(run) = parse_args(&["run", "--task=Fight{stage=\"1-7\"}"]).expect("valid")
        else {
            panic!("expected run");
        };
        assert_eq!(run.tasks.len(), 1);
    }

    #[test]
    fn run_rejects_invalid_task_specs_with_exit_code_two() {
        for spec in [
            "Recruit",
            "Fight{stage=\"\",times=6}",
            "Fight{stage=\"1-7\",times=0}",
            "Fight{stage=\"1-7\",medicine=1,stone=1}",
        ] {
            let error = parse_args(&["run", "--task", spec]).expect_err("must fail");
            assert!(
                matches!(error, CliError::InvalidTaskSpec { .. }),
                "{spec}: {error:?}"
            );
            assert!(error.next_step().contains("run --help"), "{error}");
        }
    }

    #[test]
    fn run_requires_at_least_one_task() {
        assert_eq!(parse_args(&["run"]), Err(CliError::MissingTask));
        assert_eq!(parse_args(&["run", "--json"]), Err(CliError::MissingTask));
    }

    #[test]
    fn stop_takes_no_arguments() {
        assert_eq!(parse_args(&["stop"]), Ok(Command::Stop));
        assert_eq!(
            parse_args(&["stop", "--json"]),
            Err(CliError::UnexpectedArgument("--json".to_owned()))
        );
    }

    #[test]
    fn missing_command_is_reported() {
        assert_eq!(parse_args(&[]), Err(CliError::MissingCommand));
        assert_eq!(parse_args(&["runtime"]), Err(CliError::MissingCommand));
    }
}
