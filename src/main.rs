//! lancache-rs: a LAN party download cache.
//!
//! v0.0.1 is the project skeleton. The DNS server arrives in v0.0.2 and the
//! caching proxy in v0.0.3.

use std::process::ExitCode;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> String {
    format!(
        "lancache {VERSION}\n\
         LAN party download cache for Steam, Epic, Battle.net and Windows Update\n\n\
         Usage: lancache [OPTIONS]\n\n\
         Options:\n  \
           -h, --help     Print help\n  \
           -V, --version  Print version\n"
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Run,
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut cmd = Command::Run;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => cmd = Command::Version,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(cmd)
}

fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("lancache {VERSION}");
            ExitCode::SUCCESS
        }
        Ok(Command::Run) => {
            eprintln!("lancache {VERSION}: nothing to run yet. The DNS server arrives in v0.0.2.");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage());
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_args_runs() {
        assert_eq!(parse_args(args(&[])), Ok(Command::Run));
    }

    #[test]
    fn help_and_version_flags() {
        assert_eq!(parse_args(args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse_args(args(&["-V"])), Ok(Command::Version));
    }

    #[test]
    fn unknown_flag_is_error() {
        assert!(parse_args(args(&["--bogus"])).is_err());
    }

    #[test]
    fn version_is_0_0_x() {
        assert!(
            VERSION.starts_with("0.0."),
            "version {VERSION} must stay 0.0.x"
        );
    }
}
