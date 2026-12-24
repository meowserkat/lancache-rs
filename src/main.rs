//! Command line entry point.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use lancache_rs::config::{EXAMPLE_CONFIG, default_config_path};
use lancache_rs::server::App;
use lancache_rs::service;
use lancache_rs::store::{PasswordHash, Store};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::time::ChronoLocal;

/// Log times in this machine's time zone, for example `2026-12-22 18:24:43.527`.
const LOG_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S%.3f";

#[derive(Parser, Debug)]
#[command(
    name = "lancache",
    version,
    about = "LAN party download cache for Steam, Epic, Battle.net and Windows Update"
)]
struct Cli {
    /// Path to the config file.
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the cache (the default).
    Run,
    /// One-step setup: write a config for this machine (if there is none) and install and
    /// start the background service. Needs root / Administrator.
    Setup {
        /// This machine's LAN address. Found automatically if left out.
        #[arg(long)]
        ip: Option<std::net::Ipv4Addr>,
        /// Only write the config; don't install the service.
        #[arg(long)]
        no_service: bool,
    },
    /// Check the config file and the cache-domains lists, then exit.
    CheckConfig,
    /// Print an example config file.
    ExampleConfig,
    /// Check a running cache (DNS, HTTP, HTTPS) from this machine and explain what fails.
    Diagnose,
    /// Set or change the admin page's password. Everyone who is logged in is logged out.
    SetPassword,
    /// Let the service keep its cache in this folder (then pick it on the admin page).
    /// Restarts the service.
    #[cfg(unix)]
    AllowFolder { folder: PathBuf },
    /// Install, remove or run the background service (systemd on Linux, a Windows service).
    #[command(subcommand)]
    Service(ServiceCommand),
}

#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// Install and start the service (needs root / Administrator).
    Install,
    /// Stop and remove the service.
    Uninstall,
    /// Used by Windows to start the service; not run by hand.
    Run,
}

fn init_logging(log_file: Option<PathBuf>) {
    use std::io::IsTerminal;
    let filter = EnvFilter::try_from_env("LANCACHE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let file = log_file.and_then(|p| {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()
    });
    match file {
        Some(f) => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_timer(ChronoLocal::new(LOG_TIME_FORMAT.into()))
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .init(),
        None => tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_timer(ChronoLocal::new(LOG_TIME_FORMAT.into()))
            .with_ansi(std::io::stdout().is_terminal())
            .init(),
    }
}

/// Ctrl+C, or SIGTERM on Linux (what `systemctl stop` sends), so the session is saved.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Ask twice without showing it, or read one line if the input is not a terminal.
fn ask_password() -> Result<String> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let first = rpassword::prompt_password("New admin password: ")?;
    if first != rpassword::prompt_password("Again: ")? {
        anyhow::bail!("the two passwords are not the same");
    }
    Ok(first)
}

async fn real_main(cli: Cli) -> Result<()> {
    let path = cli.config.unwrap_or_else(default_config_path);
    match cli.command.unwrap_or(Command::Run) {
        Command::ExampleConfig => {
            print!("{EXAMPLE_CONFIG}");
            Ok(())
        }
        Command::CheckConfig => {
            let app = App::open(&path).await?;
            println!(
                "Config OK: {} hostnames in {} services ({})",
                app.domains.len(),
                app.domains.services().len(),
                app.domains.services().join(", ")
            );
            Ok(())
        }
        Command::Diagnose => {
            let (_, _, cfg) = Store::open(&path)?;
            lancache_rs::diagnose::run(&cfg).await
        }
        Command::Setup { ip, no_service } => lancache_rs::setup::run(&path, ip, !no_service),
        Command::SetPassword => {
            let (store, ..) = Store::open(&path)?;
            store.set_password(PasswordHash::new(&ask_password()?)?)?;
            println!("The admin password is set. Log in on the admin page with it.");
            Ok(())
        }
        #[cfg(unix)]
        Command::AllowFolder { folder } => service::allow_folder(&folder),
        Command::Service(ServiceCommand::Install) => service::install(&path),
        Command::Service(ServiceCommand::Uninstall) => service::uninstall(),
        Command::Service(ServiceCommand::Run) => unreachable!("handled in main"),
        Command::Run => {
            if !path.exists() {
                anyhow::bail!(
                    "no config file at {}.\n\nTo set up lancache, run `lancache setup` as \
                     Administrator (Windows) or with sudo (Linux), or use the installer from the \
                     Releases page.",
                    path.display()
                );
            }
            App::open(&path).await?.run(shutdown_signal()).await
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if matches!(cli.command, Some(Command::Service(ServiceCommand::Run))) {
        // Windows services have no console: log next to the config file.
        let path = cli.config.clone().unwrap_or_else(default_config_path);
        init_logging(Some(path.with_file_name("lancache.log")));
        return match service::run_as_service(&path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e:#}");
                tracing::error!("{e:#}");
                ExitCode::FAILURE
            }
        };
    }
    init_logging(None);
    // Started by double-clicking the .exe: keep the window open so the message can be read.
    let double_clicked = cfg!(windows) && std::env::args().len() == 1;
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(real_main(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            if double_clicked {
                eprintln!("\nPress Enter to close.");
                let _ = std::io::stdin().read_line(&mut String::new());
            }
            ExitCode::FAILURE
        }
    }
}
