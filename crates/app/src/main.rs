use std::env;
use std::process::ExitCode;

use maa4linux::{AppError, run};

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
