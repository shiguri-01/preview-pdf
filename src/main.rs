mod app;
mod backend;
mod cache;
mod cli;
mod command;
mod condition;
mod config;
#[cfg(feature = "dev-tools")]
mod dev_tools;
mod error;
mod event;
mod extension;
mod highlight;
mod history;
mod input;
mod metrics;
mod outline;
mod palette;
#[cfg(any(test, feature = "dev-tools"))]
mod perf;
mod presenter;
mod render;
mod search;
#[cfg(test)]
mod tui_scenarios;
mod ui;
mod work;

use crate::app::AppBuilder;
use crate::backend::open_default_backend;
use crate::error::AppResult;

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

    let backend = open_default_backend(&options.pdf_path)?;
    let mut app = AppBuilder::new()
        .replace_options(options.config.load_options()?)
        .merge_options(options.options)
        .build()?;
    app.run(backend).await
}
