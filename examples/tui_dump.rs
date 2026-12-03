use std::io::{self, Write};
use std::path::PathBuf;

use clap::Parser;
use pvf::app::headless::{DEFAULT_HEADLESS_HEIGHT, DEFAULT_HEADLESS_WIDTH};
use pvf::app::{
    App, HeadlessConfig, HeadlessFrameSnapshot, HeadlessStep, NoticeLevel, parse_key_sequence,
};
use pvf::backend::open_default_backend;
use pvf::config::AppOptions;
use pvf::error::{AppError, AppResult};
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Parser)]
#[command(about = "Run pvf headlessly and dump rendered terminal frames")]
struct Cli {
    #[arg(long, value_name = "PATH", help = "PDF file to open")]
    pdf: PathBuf,
    #[arg(long, default_value_t = DEFAULT_HEADLESS_WIDTH, help = "Terminal width in columns")]
    width: u16,
    #[arg(long, default_value_t = DEFAULT_HEADLESS_HEIGHT, help = "Terminal height in rows")]
    height: u16,
    #[arg(
        long,
        value_name = "SEQ",
        help = "Key sequence to send (comma-separated steps, e.g. \"j,:,h,e,l,p,<enter>\" or \":goto-page 2<enter>\")"
    )]
    keys: Option<String>,
    #[arg(long, help = "Print the rendered frame after each step")]
    each_step: bool,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn run() -> AppResult<()> {
    let cli = Cli::parse();
    let steps = parse_cli_steps(cli.keys.as_deref())?;
    let backend = open_default_backend(&cli.pdf)?;
    let mut app = App::new_with_options(AppOptions::default())?;
    let config = HeadlessConfig {
        width: cli.width,
        height: cli.height,
        capture_each_step: cli.each_step,
        ..HeadlessConfig::default()
    };

    let report = app.run_headless(backend, config, steps).await?;
    let mut stdout = io::stdout().lock();
    if cli.each_step {
        for (index, frame) in report.frames.iter().enumerate() {
            if index > 0 {
                writeln!(stdout)?;
            }
            write_frame(&mut stdout, frame)?;
        }
    } else {
        write_frame(&mut stdout, &report.final_frame)?;
    }
    Ok(())
}

fn parse_cli_steps(spec: Option<&str>) -> AppResult<Vec<HeadlessStep>> {
    let Some(spec) = spec else {
        return Ok(Vec::new());
    };
    if spec.is_empty() {
        return Err(AppError::invalid_argument("--keys must not be empty"));
    }

    let mut steps = Vec::new();
    for segment in spec.split(',') {
        if segment.is_empty() {
            continue;
        }
        let keys = parse_key_sequence(segment)?;
        if keys.len() == 1 {
            steps.push(HeadlessStep::Key(keys[0]));
        } else {
            steps.push(HeadlessStep::Keys(keys));
        }
    }

    if steps.is_empty() {
        return Err(AppError::invalid_argument(
            "--keys must contain at least one key",
        ));
    }
    Ok(steps)
}

fn write_frame(out: &mut impl Write, frame: &HeadlessFrameSnapshot) -> io::Result<()> {
    let notice = frame
        .notice
        .as_ref()
        .map(|notice| {
            let level = match notice.level {
                NoticeLevel::Warning => "warning",
                NoticeLevel::Error => "error",
            };
            format!(" | notice={level}: {}", notice.message)
        })
        .unwrap_or_default();

    writeln!(
        out,
        "=== {} | p.{}/{} | zoom {:.2}x | mode={:?} | image={} | palette={} | exited={}{} ===",
        frame.label,
        frame.current_page + 1,
        frame.page_count,
        frame.zoom,
        frame.mode,
        frame.viewer_has_image,
        frame.palette_open,
        frame.exited,
        notice,
    )?;

    let width = usize::from(frame.width);
    let border = format!("+{}+", "-".repeat(width));
    writeln!(out, "{border}")?;
    for line in frame.screen.split('\n') {
        let padding = width.saturating_sub(UnicodeWidthStr::width(line));
        writeln!(out, "|{line}{}|", " ".repeat(padding))?;
    }
    writeln!(out, "{border}")?;
    Ok(())
}
