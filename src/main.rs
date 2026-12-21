//! Command line entry point.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};
use lancache_rs::config::{Config, EXAMPLE_CONFIG, default_config_path};
use lancache_rs::server::App;
use tracing_subscriber::EnvFilter;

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
    /// Check the config file and the cache-domains lists, then exit.
    CheckConfig,
    /// Print an example config file.
    ExampleConfig,
}

fn init_logging() {
    let filter = EnvFilter::try_from_env("LANCACHE_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn real_main(cli: Cli) -> Result<()> {
    let path = cli.config.unwrap_or_else(default_config_path);
    match cli.command.unwrap_or(Command::Run) {
        Command::ExampleConfig => {
            print!("{EXAMPLE_CONFIG}");
            Ok(())
        }
        Command::CheckConfig => {
            let cfg = Config::load(&path)?;
            let app = App::new(cfg).await?;
            println!(
                "Config OK: {} hostnames in {} services ({})",
                app.domains.len(),
                app.domains.services().len(),
                app.domains.services().join(", ")
            );
            Ok(())
        }
        Command::Run => {
            let cfg = Config::load(&path)?;
            App::new(cfg).await?.run(shutdown_signal()).await
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(real_main(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
