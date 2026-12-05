mod cli;
mod daemon;
mod gui;
mod theme;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command};
use pipeflow_core::PipeflowConfig;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();
    match &cli.command {
        None | Some(Command::Gui) => {
            let config_path = cli.config.unwrap_or_else(PipeflowConfig::default_path);
            gui::run_gui(config_path, cli.demo)
        }
        Some(_) => cli::run_cli(cli),
    }
}
