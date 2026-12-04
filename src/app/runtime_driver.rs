#[cfg(any(test, feature = "dev-tools"))]
use tokio::sync::mpsc::UnboundedSender;

#[cfg(any(test, feature = "dev-tools"))]
use crate::command::{CommandInvocationSource, CommandRequest};
#[cfg(any(test, feature = "dev-tools"))]
use crate::error::AppError;
use crate::error::AppResult;
#[cfg(any(test, feature = "dev-tools"))]
use crate::event::DomainEvent;
#[cfg(any(test, feature = "dev-tools"))]
use crate::metrics::PerfStats;

#[cfg(any(test, feature = "dev-tools"))]
use super::state::{Mode, Notice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeMode {
    Interactive {
        watch: bool,
    },
    #[cfg(any(test, feature = "dev-tools"))]
    Headless,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RuntimeObservation {
    pub(crate) page_count: usize,
    pub(crate) current_page: usize,
    pub(crate) mode: Mode,
    pub(crate) zoom: f32,
    pub(crate) notice: Option<Notice>,
    pub(crate) viewer_has_image: bool,
    pub(crate) palette_open: bool,
    pub(crate) current_cached: bool,
    pub(crate) render_in_flight: usize,
    pub(crate) presenter_pending: bool,
    pub(crate) redraw_pending: bool,
    pub(crate) event_queue_empty: bool,
    pub(crate) reload_in_flight: bool,
    pub(crate) search_in_flight: bool,
    pub(crate) pending_key_sequence: bool,
    pub(crate) system_idle: bool,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RuntimeDriverDecision {
    Continue,
    Finish,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RuntimeMetricsSnapshot {
    pub(crate) runtime: PerfStats,
    pub(crate) presenter: PerfStats,
}

pub(crate) trait RuntimeDriver {
    type Output;

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_iteration(
        &mut self,
        observation: &RuntimeObservation,
        handle: &mut RuntimeDriverHandle<'_>,
    ) -> AppResult<RuntimeDriverDecision>;

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_finish(
        &mut self,
        observation: RuntimeObservation,
        metrics: RuntimeMetricsSnapshot,
    ) -> AppResult<Self::Output>;

    fn on_break(&mut self) -> AppResult<Self::Output>;
}

#[cfg(any(test, feature = "dev-tools"))]
pub(crate) struct RuntimeDriverHandle<'a> {
    event_tx: &'a UnboundedSender<DomainEvent>,
}

#[cfg(any(test, feature = "dev-tools"))]
impl<'a> RuntimeDriverHandle<'a> {
    pub(crate) fn new(event_tx: &'a UnboundedSender<DomainEvent>) -> Self {
        Self { event_tx }
    }

    pub(crate) fn enqueue_event(&mut self, event: DomainEvent) -> AppResult<()> {
        self.event_tx
            .send(event)
            .map_err(|_| AppError::unsupported("runtime event channel closed"))
    }

    pub(crate) fn enqueue_command(&mut self, request: CommandRequest) -> AppResult<()> {
        self.enqueue_event(DomainEvent::Command(request))
    }

    pub(crate) fn enqueue_commands(
        &mut self,
        requests: impl IntoIterator<Item = CommandRequest>,
    ) -> AppResult<()> {
        for request in requests {
            self.enqueue_command(request)?;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub(crate) struct InteractiveRuntimeDriver;

impl RuntimeDriver for InteractiveRuntimeDriver {
    type Output = ();

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_iteration(
        &mut self,
        _observation: &RuntimeObservation,
        _handle: &mut RuntimeDriverHandle<'_>,
    ) -> AppResult<RuntimeDriverDecision> {
        Ok(RuntimeDriverDecision::Continue)
    }

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_finish(
        &mut self,
        _observation: RuntimeObservation,
        _metrics: RuntimeMetricsSnapshot,
    ) -> AppResult<Self::Output> {
        Ok(())
    }

    fn on_break(&mut self) -> AppResult<Self::Output> {
        Ok(())
    }
}

#[cfg(any(test, feature = "dev-tools"))]
pub(crate) fn binding_request(command: crate::command::Command) -> CommandRequest {
    CommandRequest::new(command, CommandInvocationSource::Binding)
}
