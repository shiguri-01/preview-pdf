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

use crate::error::{AppError, AppResult};
use crate::pdf::PdfDocument;
use crate::terminal::{GraphicsContext, InteractiveTerminal};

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
    PdfDocument::validate_path(&options.pdf_path)?;
    let file_config = options.config.load()?;
    let config = options.overrides.merge_over(file_config).resolve()?;

    let open_path = options.pdf_path.clone();
    let doc_handle = std::thread::Builder::new()
        .name("pvf-open".to_string())
        .spawn(move || PdfDocument::open(&open_path).map(Arc::new))
        .ok();

    let terminal = InteractiveTerminal::enter().map_err(|source| {
        AppError::io_with_context(source, "entering interactive terminal session")
    })?;
    let graphics = GraphicsContext::probe_interactive(config.graphics_protocol);

    let doc = match doc_handle {
        Some(handle) => handle
            .join()
            .map_err(|_| AppError::unsupported("PDF loader thread panicked"))??,
        None => Arc::new(PdfDocument::open(&options.pdf_path)?),
    };

    runtime::block_on_current_thread(runtime::run_interactive(doc, config, terminal, graphics))?
}
