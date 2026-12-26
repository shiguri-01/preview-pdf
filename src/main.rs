mod cache;
mod cli;
mod command;
mod config;
#[cfg(feature = "dev-tools")]
mod dev_tools;
mod error;
mod hints;
mod history;
mod keymap;
mod metrics;
mod outline;
mod palette;
mod pdf;
#[cfg(any(test, feature = "dev-tools"))]
mod perf;
mod render;
mod runtime;
mod search;
mod terminal;
#[cfg(test)]
mod tui_scenarios;
mod ui;
mod viewer;
mod viewport;

use std::io::IsTerminal;

use crate::error::AppResult;

fn main() {
    #[cfg(feature = "dev-tools")]
    if let Some(exit_code) = dev_tools::try_run() {
        std::process::exit(exit_code);
    }

    if let Err(err) = run() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

fn run() -> AppResult<()> {
    let options = cli::parse();
    options.validate(std::io::stdin().is_terminal())?;
    let file_config = options.config.load()?;
    let config = options.overrides.merge_over(file_config).resolve()?;
    runtime::run_interactive(&options.input, config)
}
