mod cache;
mod cli;
mod command;
mod config;
#[cfg(feature = "dev-tools")]
mod dev_tools;
mod error;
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

use std::sync::Arc;

use crate::error::AppResult;
use crate::pdf::PdfDocument;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    #[cfg(feature = "dev-tools")]
    if let Some(exit_code) = dev_tools::try_run().await {
        std::process::exit(exit_code);
    }

    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn run() -> AppResult<()> {
    let options = cli::parse();
    let doc = Arc::new(PdfDocument::open(&options.pdf_path)?);
    let file_config = options.config.load()?;
    let config = options.overrides.merge_over(file_config).resolve()?;
    runtime::run_interactive(doc, config).await
}
