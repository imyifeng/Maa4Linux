//! Command-line parsing.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use crate::config::TouchMode;

pub const USAGE: &str = "\
maa4linux — MaaCore runtime and task CLI

Usage:
  maa4linux runtime info [--json]
  maa4linux connect [options]

Commands:
  runtime info    Show the resolved runtime directory and the MaaCore version
  connect         Connect to a device and optionally save one screenshot

Connect options:
  --address <serial|host:port>   Device address (alias: --serial)
  --adb-path <path>              adb executable (default: connection.adb_path)
  --config <name>                MaaCore connection config (default: General)
  --touch-mode <mode>            maatouch, minitouch or adb (default: maatouch)
  --timeout <seconds>            Connect timeout (default: 30)
  --screencap <file>             Save one PNG frame after connecting

Options:
  --json          Print one JSON object on a single line (runtime info)
  -h, --help      Show this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    RuntimeInfo { json: bool },
    Connect(ConnectArgs),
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingCommand,
    UnknownCommand(String),
    UnexpectedArgument(String),
    MissingValue(String),
    InvalidValue {
        argument: String,
        expected: &'static str,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => {
                write!(f, "missing command; expected `runtime info` or `connect`")
            }
            Self::UnknownCommand(command) => write!(f, "unknown command: {command}"),
            Self::UnexpectedArgument(argument) => write!(f, "unexpected argument: {argument}"),
            Self::MissingValue(argument) => write!(f, "missing value for {argument}"),
            Self::InvalidValue { argument, expected } => {
                write!(f, "invalid value for {argument}: expected {expected}")
            }
        }
    }
}

impl std::error::Error for CliError {}

impl CliError {
    pub fn next_step(&self) -> &'static str {
        "run `maa4linux --help` for usage"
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
        other => Err(CliError::UnknownCommand(other.to_owned())),
    }
}

fn parse_runtime(args: impl Iterator<Item = String>) -> Result<Command, CliError> {
    let mut args = args.into_iter();

    let Some(subcommand) = args.next() else {
        return Err(CliError::MissingCommand);
    };

    if subcommand != "info" {
        return Err(CliError::UnknownCommand(format!("runtime {subcommand}")));
    }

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
            "-h" | "--help" => return Ok(Command::Help),
            _ => return Err(CliError::UnexpectedArgument(argument)),
        }
    }

    Ok(Command::Connect(connect))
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
    fn unknown_commands_are_rejected() {
        assert!(matches!(
            parse_args(&["runtime", "install"]),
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
    fn missing_command_is_reported() {
        assert_eq!(parse_args(&[]), Err(CliError::MissingCommand));
        assert_eq!(parse_args(&["runtime"]), Err(CliError::MissingCommand));
    }
}
