use std::time::{Duration, Instant};

pub(crate) use crate::app::HeadlessTerminalSession;
use crate::app::{
    RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeMetricsSnapshot,
    RuntimeObservation, binding_request,
};
use crate::command::Command;
use crate::error::{AppError, AppResult};
use crate::perf::{PerfIterationSnapshot, PerfScenarioId, PerfScenarioParameters};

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
            idle_started_at: None,
            measured_started_at: match scenario {
                PerfScenarioId::ColdFirstPage => Some(cold_started_at),
                _ => None,
            },
        }
    }

    pub(crate) fn visited_steps(&self) -> usize {
        self.command_count
    }

    pub(crate) fn measured_elapsed(&self) -> Duration {
        self.measured_started_at
            .map(|started_at| started_at.elapsed())
            .unwrap_or_default()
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
        handle: &mut RuntimeDriverHandle<'_>,
    ) -> AppResult<RuntimeDriverDecision> {
        if !observation.system_idle {
            self.idle_started_at = None;
            return Ok(RuntimeDriverDecision::Continue);
        }

        match self.scenario {
            PerfScenarioId::ColdFirstPage => Ok(RuntimeDriverDecision::Finish),
            PerfScenarioId::SteadyNextPage => {
                let last_page = observation.page_count.saturating_sub(1);
                if observation.current_page >= last_page
                    || self.command_count >= self.parameters.page_steps
                {
                    self.start_measured_window();
                    return Ok(RuntimeDriverDecision::Finish);
                }
                self.start_measured_window();
                handle.enqueue_command(binding_request(Command::NextPage))?;
                self.command_count += 1;
                Ok(RuntimeDriverDecision::Continue)
            }
            PerfScenarioId::SteadyPrevPage => {
                let last_page = observation.page_count.saturating_sub(1);
                if !self.positioned_backward_start {
                    if observation.current_page < last_page {
                        handle.enqueue_command(binding_request(Command::LastPage))?;
                        self.positioned_backward_start = true;
                        return Ok(RuntimeDriverDecision::Continue);
                    }
                    self.positioned_backward_start = true;
                }

                if observation.current_page == 0 || self.command_count >= self.parameters.page_steps
                {
                    self.start_measured_window();
                    return Ok(RuntimeDriverDecision::Finish);
                }

                self.start_measured_window();
                handle.enqueue_command(binding_request(Command::PrevPage))?;
                self.command_count += 1;
                Ok(RuntimeDriverDecision::Continue)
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
                    handle
                        .enqueue_commands((0..steps).map(|_| binding_request(Command::NextPage)))?;
                    self.command_count += steps;
                    self.rapid_commands_sent = true;
                    return Ok(if steps == 0 {
                        RuntimeDriverDecision::Finish
                    } else {
                        RuntimeDriverDecision::Continue
                    });
                }
                Ok(if self.rapid_commands_sent {
                    RuntimeDriverDecision::Finish
                } else {
                    RuntimeDriverDecision::Continue
                })
            }
            PerfScenarioId::ZoomStep => {
                if !self.initial_idle_seen {
                    self.initial_idle_seen = true;
                    self.start_measured_window();
                    handle.enqueue_command(binding_request(Command::ZoomIn))?;
                    self.command_count += 1;
                    self.zoomed_in = true;
                    return Ok(RuntimeDriverDecision::Continue);
                }
                if self.zoomed_in && !self.zoomed_out {
                    handle.enqueue_command(binding_request(Command::ZoomOut))?;
                    self.command_count += 1;
                    self.zoomed_out = true;
                    return Ok(RuntimeDriverDecision::Continue);
                }
                Ok(if self.zoomed_out {
                    RuntimeDriverDecision::Finish
                } else {
                    RuntimeDriverDecision::Continue
                })
            }
            PerfScenarioId::IdleSettledRedraw => {
                let Some(started_at) = self.idle_started_at else {
                    let started_at = Instant::now();
                    self.idle_started_at = Some(started_at);
                    self.measured_started_at = Some(started_at);
                    return Ok(RuntimeDriverDecision::Continue);
                };
                Ok(
                    if started_at.elapsed().as_millis()
                        >= u128::from(self.parameters.idle_duration_ms)
                    {
                        RuntimeDriverDecision::Finish
                    } else {
                        RuntimeDriverDecision::Continue
                    },
                )
            }
        }
    }

    fn on_finish(
        &mut self,
        observation: RuntimeObservation,
        metrics: RuntimeMetricsSnapshot,
    ) -> AppResult<Self::Output> {
        Ok(PerfIterationSnapshot {
            runtime: metrics.runtime,
            presenter: metrics.presenter,
            wall_time: self.measured_elapsed(),
            final_page: observation.current_page,
            visited_steps: self.visited_steps(),
        })
    }

    fn on_break(&mut self) -> AppResult<Self::Output> {
        Err(AppError::unsupported(
            "perf run ended before producing a report",
        ))
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use crate::app::{
        Mode, RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeObservation,
    };
    use crate::event::DomainEvent;
    use crate::perf::{PerfScenarioId, PerfScenarioParameters};

    use super::PerfRuntimeDriver;

    fn observation(
        current_page: usize,
        page_count: usize,
        system_idle: bool,
    ) -> RuntimeObservation {
        RuntimeObservation {
            page_count,
            current_page,
            mode: Mode::Normal,
            zoom: 1.0,
            notice: None,
            viewer_has_image: system_idle,
            palette_open: false,
            current_cached: system_idle,
            render_in_flight: 0,
            presenter_pending: false,
            redraw_pending: false,
            event_queue_empty: true,
            reload_in_flight: false,
            search_in_flight: false,
            pending_key_sequence: false,
            system_idle,
        }
    }

    #[test]
    fn non_cold_scenario_starts_measured_window_after_initial_idle() {
        let (tx, _rx) = unbounded_channel();
        let mut driver = PerfRuntimeDriver::new(
            PerfScenarioId::RapidNextPage,
            PerfScenarioParameters {
                page_steps: 2,
                idle_duration_ms: 0,
            },
            std::time::Instant::now(),
        );

        assert!(driver.measured_started_at.is_none());
        let mut handle = RuntimeDriverHandle::new(&tx);
        assert!(matches!(
            driver
                .on_iteration(&observation(0, 3, false), &mut handle)
                .expect("driver should advance"),
            RuntimeDriverDecision::Continue
        ));
        assert!(driver.measured_started_at.is_none());

        assert!(matches!(
            driver
                .on_iteration(&observation(0, 3, true), &mut handle)
                .expect("driver should advance"),
            RuntimeDriverDecision::Continue
        ));
        assert!(driver.measured_started_at.is_some());
        assert_eq!(driver.visited_steps(), 2);
    }

    #[test]
    fn steady_prev_starts_measured_window_after_last_page_positioning() {
        let (tx, mut rx) = unbounded_channel();
        let mut driver = PerfRuntimeDriver::new(
            PerfScenarioId::SteadyPrevPage,
            PerfScenarioParameters {
                page_steps: 1,
                idle_duration_ms: 0,
            },
            std::time::Instant::now(),
        );
        let mut handle = RuntimeDriverHandle::new(&tx);

        assert!(matches!(
            driver
                .on_iteration(&observation(0, 3, true), &mut handle)
                .expect("driver should advance"),
            RuntimeDriverDecision::Continue
        ));
        assert!(driver.measured_started_at.is_none());
        assert!(matches!(
            rx.try_recv().expect("last page command should be queued"),
            DomainEvent::Command(_)
        ));

        assert!(matches!(
            driver
                .on_iteration(&observation(2, 3, true), &mut handle)
                .expect("driver should advance"),
            RuntimeDriverDecision::Continue
        ));
        assert!(driver.measured_started_at.is_some());
        assert_eq!(driver.visited_steps(), 1);
    }
}
