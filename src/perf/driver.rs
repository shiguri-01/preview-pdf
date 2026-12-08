use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::command::{Action, BoundCommand};
use crate::error::{AppError, AppResult};
use crate::metrics::PerfStats;
use crate::perf::{PerfIterationSnapshot, PerfScenarioId, PerfScenarioParameters};
use crate::runtime::{DriverDecision, RuntimeDriver, RuntimeEvent, RuntimeObservation};
use crate::search::SearchMatcherKind;

pub(crate) const PERF_HEADLESS_WIDTH: u16 = 120;
pub(crate) const PERF_HEADLESS_HEIGHT: u16 = 40;

pub(crate) struct PerfRuntimeDriver {
    scenario: PerfScenarioId,
    parameters: PerfScenarioParameters,
    command_count: usize,
    positioned_backward_start: bool,
    rapid_commands_sent: bool,
    initial_idle_seen: bool,
    zoomed_in: bool,
    zoomed_out: bool,
    search_submitted: bool,
    idle_started_at: Option<Instant>,
    measured_started_at: Option<Instant>,
}

impl PerfRuntimeDriver {
    pub(crate) fn new(
        scenario: PerfScenarioId,
        parameters: PerfScenarioParameters,
        cold_started_at: Instant,
    ) -> Self {
        Self {
            scenario,
            parameters,
            command_count: 0,
            positioned_backward_start: false,
            rapid_commands_sent: false,
            initial_idle_seen: false,
            zoomed_in: false,
            zoomed_out: false,
            search_submitted: false,
            idle_started_at: None,
            measured_started_at: match scenario {
                PerfScenarioId::ColdFirstPage => Some(cold_started_at),
                _ => None,
            },
        }
    }

    fn start_measured_window(&mut self) {
        self.measured_started_at.get_or_insert_with(Instant::now);
    }
}

impl RuntimeDriver for PerfRuntimeDriver {
    type Output = PerfIterationSnapshot;

    fn on_iteration(
        &mut self,
        observation: &RuntimeObservation,
        tx: &UnboundedSender<RuntimeEvent>,
    ) -> AppResult<DriverDecision> {
        if !observation.system_idle {
            self.idle_started_at = None;
            return Ok(DriverDecision::Continue);
        }

        match self.scenario {
            PerfScenarioId::ColdFirstPage => Ok(DriverDecision::Finish),
            PerfScenarioId::SteadyNextPage => {
                let last_page = observation.page_count.saturating_sub(1);
                if observation.current_page >= last_page
                    || self.command_count >= self.parameters.page_steps
                {
                    self.start_measured_window();
                    return Ok(DriverDecision::Finish);
                }
                self.start_measured_window();
                send_cmd(tx, BoundCommand::NextPage)?;
                self.command_count += 1;
                Ok(DriverDecision::Continue)
            }
            PerfScenarioId::SteadyPrevPage => {
                let last_page = observation.page_count.saturating_sub(1);
                if !self.positioned_backward_start {
                    if observation.current_page < last_page {
                        send_cmd(tx, BoundCommand::LastPage)?;
                        self.positioned_backward_start = true;
                        return Ok(DriverDecision::Continue);
                    }
                    self.positioned_backward_start = true;
                }
                if observation.current_page == 0 || self.command_count >= self.parameters.page_steps
                {
                    self.start_measured_window();
                    return Ok(DriverDecision::Finish);
                }
                self.start_measured_window();
                send_cmd(tx, BoundCommand::PrevPage)?;
                self.command_count += 1;
                Ok(DriverDecision::Continue)
            }
            PerfScenarioId::RapidNextPage => {
                if !self.initial_idle_seen {
                    self.initial_idle_seen = true;
                    self.start_measured_window();
                    let last_page = observation.page_count.saturating_sub(1);
                    let steps = self
                        .parameters
                        .page_steps
                        .min(last_page.saturating_sub(observation.current_page));
                    for _ in 0..steps {
                        send_cmd(tx, BoundCommand::NextPage)?;
                    }
                    self.command_count += steps;
                    self.rapid_commands_sent = true;
                    return Ok(if steps == 0 {
                        DriverDecision::Finish
                    } else {
                        DriverDecision::Continue
                    });
                }
                Ok(if self.rapid_commands_sent {
                    DriverDecision::Finish
                } else {
                    DriverDecision::Continue
                })
            }
            PerfScenarioId::ZoomStep => {
                if !self.initial_idle_seen {
                    self.initial_idle_seen = true;
                    self.start_measured_window();
                    send_cmd(tx, BoundCommand::ZoomIn)?;
                    self.command_count += 1;
                    self.zoomed_in = true;
                    return Ok(DriverDecision::Continue);
                }
                if self.zoomed_in && !self.zoomed_out {
                    send_cmd(tx, BoundCommand::ZoomOut)?;
                    self.command_count += 1;
                    self.zoomed_out = true;
                    return Ok(DriverDecision::Continue);
                }
                Ok(if self.zoomed_out {
                    DriverDecision::Finish
                } else {
                    DriverDecision::Continue
                })
            }
            PerfScenarioId::IdleSettledRedraw => {
                let Some(started_at) = self.idle_started_at else {
                    let started_at = Instant::now();
                    self.idle_started_at = Some(started_at);
                    self.measured_started_at = Some(started_at);
                    return Ok(DriverDecision::ContinueUntil(
                        started_at + Duration::from_millis(self.parameters.idle_duration_ms),
                    ));
                };
                let finish_at =
                    started_at + Duration::from_millis(self.parameters.idle_duration_ms);
                Ok(if Instant::now() >= finish_at {
                    DriverDecision::Finish
                } else {
                    DriverDecision::ContinueUntil(finish_at)
                })
            }
            PerfScenarioId::SearchDocument => {
                if !self.search_submitted {
                    self.search_submitted = true;
                    self.start_measured_window();
                    send_action(
                        tx,
                        Action::SubmitSearch {
                            query: "latency".to_string(),
                            matcher: SearchMatcherKind::ContainsInsensitive,
                        },
                    )?;
                    self.command_count += 1;
                    return Ok(DriverDecision::Continue);
                }
                Ok(DriverDecision::Finish)
            }
        }
    }

    fn on_finish(
        &mut self,
        observation: RuntimeObservation,
        perf: PerfStats,
    ) -> AppResult<Self::Output> {
        Ok(PerfIterationSnapshot {
            stats: perf,
            wall_time: self
                .measured_started_at
                .map(|s| s.elapsed())
                .unwrap_or_default(),
            final_page: observation.current_page,
            visited_steps: self.command_count,
        })
    }

    fn on_break(&mut self) -> AppResult<Self::Output> {
        Err(AppError::unsupported(
            "perf run ended before producing a report",
        ))
    }
}

fn send_action(tx: &UnboundedSender<RuntimeEvent>, action: Action) -> AppResult<()> {
    tx.send(RuntimeEvent::Action(action))
        .map_err(|_| AppError::unsupported("runtime event channel closed"))
}

fn send_cmd(tx: &UnboundedSender<RuntimeEvent>, cmd: BoundCommand) -> AppResult<()> {
    send_action(tx, Action::Command(cmd))
}
