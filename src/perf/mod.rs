#[cfg(feature = "dev-tools")]
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui_image::picker::ProtocolType;
use serde::Serialize;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::metrics::{PerfStats, RedrawReasonCounts};
use crate::pdf::PdfDocument;
use crate::runtime::run_driver;
use crate::terminal::{GraphicsContext, HeadlessTerminal};

use driver::{PERF_HEADLESS_HEIGHT, PERF_HEADLESS_WIDTH, PerfRuntimeDriver};
use summary::{build_aggregate_report, build_iteration_report, merge_stats};

mod driver;
mod summary;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricSummary {
    pub count: usize,
    pub avg_ms: f64,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScalarSummary {
    pub count: usize,
    pub avg: f64,
    pub min: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhaseMetricsSummary {
    pub render_ms: MetricSummary,
    pub encode_ms: MetricSummary,
    pub blit_ms: MetricSummary,
    pub render_queue_wait_ms: MetricSummary,
    pub encode_queue_wait_ms: MetricSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RedrawSummary {
    pub total: u64,
    pub by_reason: RedrawReasonCounts,
    pub pending_work_redraw_ratio: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueueSummary {
    pub render_depth: ScalarSummary,
    pub render_in_flight: ScalarSummary,
    pub render_canceled_total: usize,
    pub encode_depth: ScalarSummary,
    pub encode_in_flight: ScalarSummary,
    pub encode_canceled_total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CacheSummary {
    pub l1_hit_rate: f64,
    pub l2_hit_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfIterationReport {
    pub iteration_index: usize,
    pub wall_time_ms: f64,
    pub phase_metrics: PhaseMetricsSummary,
    pub redraw: RedrawSummary,
    pub queues: QueueSummary,
    pub cache: CacheSummary,
    pub final_page: usize,
    pub visited_steps: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfAggregateReport {
    pub wall_time_ms: MetricSummary,
    pub phase_metrics: PhaseMetricsSummary,
    pub redraw: RedrawSummary,
    pub queues: QueueSummary,
    pub cache: CacheSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfScenarioParameters {
    pub page_steps: usize,
    pub idle_duration_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum PerfProtocol {
    #[default]
    Halfblocks,
    Sixel,
    Kitty,
    Iterm2,
}

impl From<PerfProtocol> for ProtocolType {
    fn from(value: PerfProtocol) -> Self {
        match value {
            PerfProtocol::Halfblocks => Self::Halfblocks,
            PerfProtocol::Sixel => Self::Sixel,
            PerfProtocol::Kitty => Self::Kitty,
            PerfProtocol::Iterm2 => Self::Iterm2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum PerfScenarioId {
    ColdFirstPage,
    SteadyNextPage,
    SteadyPrevPage,
    RapidNextPage,
    ZoomStep,
    IdleSettledRedraw,
    SearchDocument,
}

impl PerfScenarioId {
    pub const ALL: [Self; 7] = [
        Self::ColdFirstPage,
        Self::SteadyNextPage,
        Self::SteadyPrevPage,
        Self::RapidNextPage,
        Self::ZoomStep,
        Self::IdleSettledRedraw,
        Self::SearchDocument,
    ];

    pub fn all() -> &'static [Self] {
        &Self::ALL
    }

    pub fn parameters(self, run: &PerfSuiteConfig) -> PerfScenarioParameters {
        PerfScenarioParameters {
            page_steps: match self {
                Self::ColdFirstPage | Self::IdleSettledRedraw | Self::SearchDocument => 0,
                Self::ZoomStep => 2,
                Self::SteadyNextPage | Self::SteadyPrevPage | Self::RapidNextPage => run.page_steps,
            },
            idle_duration_ms: match self {
                Self::IdleSettledRedraw => run.idle_ms,
                _ => 0,
            },
        }
    }

    fn uses_configured_page_steps(self) -> bool {
        matches!(
            self,
            Self::SteadyNextPage | Self::SteadyPrevPage | Self::RapidNextPage
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::ColdFirstPage => "cold-first-page",
            Self::SteadyNextPage => "steady-next-page",
            Self::SteadyPrevPage => "steady-prev-page",
            Self::RapidNextPage => "rapid-next-page",
            Self::ZoomStep => "zoom-step",
            Self::IdleSettledRedraw => "idle-settled-redraw",
            Self::SearchDocument => "search-document",
        }
    }
}

impl FromStr for PerfScenarioId {
    type Err = AppError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        <Self as clap::ValueEnum>::from_str(value, false)
            .map_err(|_| AppError::invalid_argument(format!("unknown perf scenario: {value}")))
    }
}

impl std::fmt::Display for PerfScenarioId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerfSuiteConfig {
    pub pdf_path: PathBuf,
    pub scenarios: Vec<PerfScenarioId>,
    pub protocol: PerfProtocol,
    pub warmup_iterations: usize,
    pub measured_iterations: usize,
    pub page_steps: usize,
    pub idle_ms: u64,
}

impl Default for PerfSuiteConfig {
    fn default() -> Self {
        Self {
            pdf_path: PathBuf::new(),
            scenarios: PerfScenarioId::all().to_vec(),
            protocol: PerfProtocol::Halfblocks,
            warmup_iterations: 1,
            measured_iterations: 5,
            page_steps: 8,
            idle_ms: 250,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PerfIterationSnapshot {
    pub stats: PerfStats,
    pub wall_time: Duration,
    pub final_page: usize,
    pub visited_steps: usize,
}

impl PerfIterationSnapshot {
    pub fn into_report(self, iteration_index: usize) -> PerfIterationReport {
        build_iteration_report(
            iteration_index,
            self.wall_time,
            &self.stats,
            self.final_page,
            self.visited_steps,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfPdfInfo {
    pub path: String,
    pub doc_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PerfRunInfo {
    pub warmup_iterations: usize,
    pub measured_iterations: usize,
    pub page_steps: usize,
    pub idle_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfScenarioReport {
    pub id: PerfScenarioId,
    pub parameters: PerfScenarioParameters,
    pub aggregate: PerfAggregateReport,
    pub iterations: Vec<PerfIterationReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PerfSuiteReport {
    pub version: u32,
    pub generated_at_unix_ms: u128,
    pub backend: PerfPdfInfo,
    pub run: PerfRunInfo,
    pub scenarios: Vec<PerfScenarioReport>,
}

impl PerfScenarioReport {
    pub fn from_iterations(
        scenario: PerfScenarioId,
        run: &PerfSuiteConfig,
        measured: Vec<PerfIterationSnapshot>,
    ) -> Self {
        let wall_samples: Vec<f64> = measured
            .iter()
            .map(|snapshot| snapshot.wall_time.as_secs_f64() * 1000.0)
            .collect();
        let iterations: Vec<PerfIterationReport> = measured
            .iter()
            .cloned()
            .enumerate()
            .map(|(idx, snapshot)| snapshot.into_report(idx))
            .collect();
        let summary_stats = merge_stats(measured.iter().map(|snapshot| &snapshot.stats));

        Self {
            id: scenario,
            parameters: scenario.parameters(run),
            aggregate: build_aggregate_report(&summary_stats, &wall_samples),
            iterations,
        }
    }
}

impl PerfSuiteReport {
    pub fn new(
        pdf_path: &Path,
        doc_id: u64,
        run: &PerfSuiteConfig,
        scenarios: Vec<PerfScenarioReport>,
    ) -> Self {
        Self {
            version: 1,
            generated_at_unix_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis())
                .unwrap_or(0),
            backend: PerfPdfInfo {
                path: pdf_path.display().to_string(),
                doc_id,
            },
            run: PerfRunInfo {
                warmup_iterations: run.warmup_iterations,
                measured_iterations: run.measured_iterations,
                page_steps: run.page_steps,
                idle_ms: run.idle_ms,
            },
            scenarios,
        }
    }
}

pub async fn run_suite(config: PerfSuiteConfig) -> AppResult<PerfSuiteReport> {
    validate_suite_config(&config)?;
    let total_iterations = config
        .warmup_iterations
        .checked_add(config.measured_iterations)
        .ok_or_else(|| AppError::invalid_argument("perf iteration count overflow"))?;
    let mut doc_id = None;
    let mut scenario_reports = Vec::with_capacity(config.scenarios.len());

    for scenario in config.scenarios.iter().copied() {
        let mut measured = Vec::with_capacity(config.measured_iterations);
        let parameters = scenario.parameters(&config);
        for iteration in 0..total_iterations {
            let iteration_started_at = Instant::now();
            let doc = Arc::new(PdfDocument::open(&config.pdf_path)?);
            doc_id.get_or_insert(doc.epoch().0);
            let (terminal, _) = HeadlessTerminal::new(PERF_HEADLESS_WIDTH, PERF_HEADLESS_HEIGHT)
                .map_err(|source| {
                    AppError::io_with_context(source, "initializing perf terminal")
                })?;
            let driver = PerfRuntimeDriver::new(scenario, parameters.clone(), iteration_started_at);
            let graphics = GraphicsContext::headless_for_protocol(config.protocol.into());
            let snapshot =
                run_driver(doc, AppConfig::default(), terminal, graphics, true, driver).await?;
            if iteration >= config.warmup_iterations {
                measured.push(snapshot);
            }
        }
        scenario_reports.push(PerfScenarioReport::from_iterations(
            scenario, &config, measured,
        ));
    }

    let doc_id = doc_id.ok_or_else(|| AppError::unsupported("perf run did not open the PDF"))?;
    Ok(PerfSuiteReport::new(
        &config.pdf_path,
        doc_id,
        &config,
        scenario_reports,
    ))
}

fn validate_suite_config(config: &PerfSuiteConfig) -> AppResult<()> {
    if config.pdf_path.as_os_str().is_empty() {
        return Err(AppError::invalid_argument("--pdf is required"));
    }
    if config.scenarios.is_empty() {
        return Err(AppError::invalid_argument(
            "perf run requires at least one scenario",
        ));
    }
    if config.measured_iterations == 0 {
        return Err(AppError::invalid_argument(
            "perf run requires at least one measured iteration",
        ));
    }
    if config.page_steps == 0
        && config
            .scenarios
            .iter()
            .any(|scenario| scenario.uses_configured_page_steps())
    {
        return Err(AppError::invalid_argument(
            "--page-steps must be greater than zero",
        ));
    }
    Ok(())
}

#[cfg(feature = "dev-tools")]
pub fn write_report(report: &PerfSuiteReport, out: Option<&Path>) -> AppResult<()> {
    let json = serde_json::to_string_pretty(report)
        .map_err(|err| AppError::unsupported(format!("failed to serialize perf report: {err}")))?;

    match out {
        Some(path) => fs::write(path, format!("{json}\n"))?,
        #[expect(
            clippy::print_stdout,
            reason = "headless perf CLI prints JSON report to stdout when --out is omitted"
        )]
        None => println!("{json}"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::pdf::test_support::{build_pdf, write_temp_pdf};

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runtime_smoke_returns_all_scenarios() {
        let file = write_temp_pdf("perf_smoke", &build_pdf(&["One", "Two", "Three", "Four"]));

        let report = run_suite(PerfSuiteConfig {
            pdf_path: file.to_path_buf(),
            scenarios: PerfScenarioId::all().to_vec(),
            protocol: PerfProtocol::Halfblocks,
            warmup_iterations: 0,
            measured_iterations: 1,
            page_steps: 2,
            idle_ms: 20,
        })
        .await
        .expect("perf suite should succeed");

        assert_eq!(report.scenarios.len(), PerfScenarioId::ALL.len());
    }
}
