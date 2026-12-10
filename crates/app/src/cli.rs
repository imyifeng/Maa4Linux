//! Command-line parsing. `runtime info` and `runtime install` exist today.

use std::fmt;

pub const USAGE: &str = "\
maa4linux — MaaCore runtime and task CLI

Usage:
  maa4linux runtime info [--json]
  maa4linux runtime install [--force] [--from <目录|tar.gz>]

Commands:
  runtime info     Show the resolved runtime directory and the MaaCore version
  runtime install  Download and verify a runtime, or take over an existing one

Options:
  --json           Print one JSON object on a single line
  --force          Reinstall even when the runtime already exists
  --from <path>    Use an existing MAA directory or a local .tar.gz package
  -h, --help       Show this help
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    RuntimeInfo { json: bool },
    RuntimeInstall { force: bool, from: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    MissingCommand,
    UnknownCommand(String),
    UnexpectedArgument(String),
    MissingValue(&'static str),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => write!(f, "missing command; expected `runtime info`"),
            Self::UnknownCommand(command) => write!(f, "unknown command: {command}"),
            Self::UnexpectedArgument(argument) => write!(f, "unexpected argument: {argument}"),
            Self::MissingValue(option) => write!(f, "missing value for {option}"),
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
                let value = args.next().ok_or(CliError::MissingValue("--from"))?;
                from = Some(value);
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
    fn help_flag_is_parsed() {
        assert_eq!(parse_args(&["--help"]), Ok(Command::Help));
        assert_eq!(parse_args(&["-h"]), Ok(Command::Help));
        assert_eq!(
            parse_args(&["runtime", "info", "--help"]),
            Ok(Command::Help)
        );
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
            Err(CliError::MissingValue("--from"))
        );
    }

    #[test]
    fn unknown_commands_are_rejected() {
        assert!(matches!(
            parse_args(&["runtime", "remove"]),
            Err(CliError::UnknownCommand(_))
        ));
        assert!(matches!(
            parse_args(&["connect"]),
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
    }

    #[test]
    fn missing_command_is_reported() {
        assert_eq!(parse_args(&[]), Err(CliError::MissingCommand));
        assert_eq!(parse_args(&["runtime"]), Err(CliError::MissingCommand));
    }
}
