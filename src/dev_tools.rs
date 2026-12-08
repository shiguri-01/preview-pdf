use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use clap::Parser;
use unicode_width::UnicodeWidthStr;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::pdf::{InputSource, PdfDocument};
use crate::perf::{PerfProtocol, PerfScenarioId, PerfSuiteConfig, run_suite, write_report};
use crate::runtime::{
    HeadlessConfig, HeadlessFrameSnapshot, HeadlessStep, block_on_current_thread, run_headless,
};
use crate::viewer::NoticeLevel;

pub(crate) fn try_run() -> Option<i32> {
    let mut args = std::env::args_os();
    let _bin = args.next();
    let command = args.next()?;

    if command == "tui-dump" {
        let mut argv = vec![OsString::from("pvf tui-dump")];
        argv.extend(args);
        let cli = TuiDumpCli::parse_from(argv);
        return Some(match run_tui_dump(cli) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        });
    }

    if command == "perf" {
        let mut argv = vec![OsString::from("pvf perf")];
        argv.extend(args);
        let args = PerfCli::parse_from(argv);
        return Some(run_perf(args));
    }

    None
}

#[derive(Debug, Parser)]
#[command(
    name = "pvf tui-dump",
    about = "Run pvf headlessly and dump rendered terminal frames"
)]
struct TuiDumpCli {
    #[arg(long, value_name = "PATH", help = "PDF file to open, or '-' for stdin")]
    pdf: PathBuf,
    #[arg(long, default_value_t = HeadlessConfig::default().width, help = "Terminal width in columns")]
    width: u16,
    #[arg(long, default_value_t = HeadlessConfig::default().height, help = "Terminal height in rows")]
    height: u16,
    #[arg(
        long,
        value_name = "SEQ",
        help = "Key sequence to send (comma-separated steps; use <comma> for a literal comma, e.g. \"j,:goto-page 2<enter>\")"
    )]
    keys: Option<String>,
    #[arg(long, help = "Print the rendered frame after each step")]
    each_step: bool,
}

fn run_tui_dump(cli: TuiDumpCli) -> AppResult<()> {
    let steps = parse_cli_steps(cli.keys.as_deref())?;
    let doc = Arc::new(match InputSource::from_arg(cli.pdf) {
        InputSource::File(path) => PdfDocument::open(&path)?,
        InputSource::Stdin => PdfDocument::open_stdin()?,
    });
    let config = HeadlessConfig {
        width: cli.width,
        height: cli.height,
        capture_each_step: cli.each_step,
        ..HeadlessConfig::default()
    };

    let report = block_on_current_thread(run_headless(doc, AppConfig::default(), config, steps))?;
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
        steps.push(HeadlessStep::keys(segment)?);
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

#[derive(Debug, Parser)]
#[command(
    name = "pvf perf",
    version,
    about = "Headless pvf performance diagnostics"
)]
struct PerfCli {
    #[arg(long = "pdf", value_name = "PATH")]
    pdf_path: PathBuf,

    #[arg(long, value_name = "ID|all")]
    scenario: Vec<String>,

    #[arg(long, value_enum, default_value_t = PerfProtocol::Halfblocks)]
    protocol: PerfProtocol,

    #[arg(long, default_value_t = 1)]
    warmup: usize,

    #[arg(long, default_value_t = 5)]
    iterations: usize,

    #[arg(long, default_value_t = 8)]
    page_steps: usize,

    #[arg(long, default_value_t = 250)]
    idle_ms: u64,

    #[arg(long, value_name = "PATH")]
    out: Option<PathBuf>,
}

impl PerfCli {
    fn suite_config(&self) -> AppResult<PerfSuiteConfig> {
        let scenarios = parse_scenarios(&self.scenario)?;
        Ok(PerfSuiteConfig {
            pdf_path: self.pdf_path.clone(),
            scenarios,
            protocol: self.protocol,
            warmup_iterations: self.warmup,
            measured_iterations: self.iterations,
            page_steps: self.page_steps,
            idle_ms: self.idle_ms,
        })
    }
}

fn run_perf(args: PerfCli) -> i32 {
    let config = match args.suite_config() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return 2;
        }
    };

    match block_on_current_thread(run_suite(config))
        .and_then(|report| write_report(&report, args.out.as_deref()))
    {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn parse_scenarios(values: &[String]) -> AppResult<Vec<PerfScenarioId>> {
    if values.is_empty() || values.iter().any(|value| value == "all") {
        return Ok(PerfScenarioId::all().to_vec());
    }

    values
        .iter()
        .map(|value| PerfScenarioId::from_str(value))
        .collect::<Result<Vec<_>, AppError>>()
}
