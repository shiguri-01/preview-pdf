use std::sync::Arc;
use std::time::Duration;

use crate::backend::SharedPdfBackend;
use crate::command::{Command, CommandLifecycleEffect, CommandOutcome, CommandRequest, PanAmount};
use crate::error::{AppError, AppResult};
use crate::event::{
    AppEvent, DocumentReloadReason, DocumentReloadRequest, DocumentReloadResult, DomainEvent,
};
use crate::metrics::RedrawReason;
use crate::palette::PaletteKind;
use crate::presenter::PresenterBackgroundEvent;
use crate::render::worker::RenderWorker;

use super::actors::RenderCompleteContext;
use super::core::App;
use super::input_ops::KeyEventOutcome;
use super::runtime::{
    ActiveDocument, AppRuntime, RuntimeControl, RuntimeEvent, terminate_process_now,
};
use super::runtime_driver::RuntimeMode;
use super::state::{Mode, notice_action_for_error};
use super::terminal_session::{TerminalSession, TerminalSurface};

const FILE_RELOAD_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1_000),
    Duration::from_millis(1_500),
    Duration::from_millis(2_000),
];

impl App {
    pub(super) fn handle_waited_event<S>(
        &mut self,
        waited: RuntimeEvent,
        runtime: &mut AppRuntime<S>,
        document: &mut ActiveDocument,
    ) -> AppResult<RuntimeControl>
    where
        S: TerminalSession,
    {
        // Wake events are not guaranteed to arrive before the next input event, so the
        // runtime checks for timed-out sequences at the start of every iteration as well.
        let focus_before_timeout = self.input_focus();
        let timeout_outcome = runtime
            .input_actor
            .handle_timeout(&mut self.interaction, &mut self.state)?;
        if matches!(
            self.apply_input_outcome(runtime, document, timeout_outcome)?,
            RuntimeControl::Break
        ) {
            return Ok(RuntimeControl::Break);
        }
        if matches!(waited, RuntimeEvent::Event(DomainEvent::Input(_)))
            && self.input_focus() != focus_before_timeout
        {
            return Ok(RuntimeControl::Continue);
        }

        match waited {
            RuntimeEvent::Event(DomainEvent::Input(event)) => {
                let outcome = runtime.input_actor.handle_terminal_event(
                    event,
                    &mut self.interaction,
                    &mut self.state,
                )?;
                if matches!(
                    self.apply_input_outcome(runtime, document, outcome)?,
                    RuntimeControl::Break
                ) {
                    return Ok(RuntimeControl::Break);
                }
            }
            RuntimeEvent::Event(DomainEvent::InputError(message)) => {
                self.state
                    .set_error_notice(format!("input error: {message}"));
                self.request_redraw(runtime, RedrawReason::InputError);
            }
            RuntimeEvent::Event(DomainEvent::FileWatchError(message)) => {
                self.state
                    .set_error_notice(format!("file watch error: {message}"));
                self.request_redraw(runtime, RedrawReason::StateChanged);
            }
            RuntimeEvent::Event(DomainEvent::Command(request)) => {
                if matches!(
                    self.handle_command_event(request, runtime, document)?,
                    RuntimeControl::Break
                ) {
                    return Ok(RuntimeControl::Break);
                }
            }
            RuntimeEvent::Event(DomainEvent::App(event)) => {
                let needs_redraw = !matches!(event, AppEvent::CommandExecuted { .. });
                self.interaction.handle_app_event(&mut self.state, &event);
                if needs_redraw {
                    self.request_redraw(runtime, RedrawReason::AppEvent);
                }
            }
            RuntimeEvent::Event(DomainEvent::ExtensionWorker(events)) => {
                let completed_search = events.iter().any(|event| {
                    matches!(
                        event,
                        crate::extension::ExtensionWorkerEvent::Search(
                            crate::search::SearchEvent::Completed { .. }
                        )
                    )
                });
                if self
                    .interaction
                    .handle_extension_worker_events(&mut self.state, events)
                {
                    if completed_search {
                        runtime.search_in_flight = false;
                    }
                    self.request_redraw(runtime, RedrawReason::AppEvent);
                }
            }
            RuntimeEvent::Event(DomainEvent::RenderComplete(completed)) => {
                if runtime.render_actor.handle_render_complete(
                    &mut self.render,
                    &mut self.state,
                    completed,
                    RenderCompleteContext {
                        render_policy: &self.render_policy,
                        session: &runtime.session,
                        backend: document.backend.as_ref(),
                        input_actor: &runtime.input_actor,
                        prefetch_pause_after_input: runtime.prefetch_pause_after_input,
                        in_flight_len: runtime.render_worker.in_flight_len(),
                    },
                ) {
                    self.request_redraw(runtime, RedrawReason::RenderComplete);
                }
            }
            RuntimeEvent::Event(DomainEvent::EncodeComplete(
                PresenterBackgroundEvent::EncodeComplete { redraw_requested },
            )) => {
                if redraw_requested {
                    self.request_redraw(runtime, RedrawReason::RenderComplete);
                }
            }
            RuntimeEvent::Event(DomainEvent::PrefetchTick) => {
                runtime.render_actor.mark_prefetch_due();
            }
            RuntimeEvent::Event(DomainEvent::RedrawTick) => {
                self.request_redraw(runtime, RedrawReason::Timer);
            }
            RuntimeEvent::Event(DomainEvent::ReloadDocument(request)) => {
                self.request_document_reload(runtime, document, request);
            }
            RuntimeEvent::Event(DomainEvent::DocumentReloaded(result)) => {
                self.handle_document_reload_result(runtime, document, result)?;
            }
            RuntimeEvent::Event(DomainEvent::Wake) => {}
            RuntimeEvent::Closed => return Ok(RuntimeControl::Break),
        }
        Ok(RuntimeControl::Continue)
    }

    fn input_focus(&self) -> (Mode, Option<PaletteKind>) {
        (
            self.state.mode,
            self.interaction.palette.session.active_kind(),
        )
    }

    fn apply_input_outcome<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        document: &mut ActiveDocument,
        outcome: KeyEventOutcome,
    ) -> AppResult<RuntimeControl>
    where
        S: TerminalSession,
    {
        if outcome.redraw {
            self.request_redraw(runtime, RedrawReason::Input);
        }
        for request in outcome.commands {
            if matches!(
                self.handle_command_event(request, runtime, document)?,
                RuntimeControl::Break
            ) {
                return Ok(RuntimeControl::Break);
            }
        }
        Ok(RuntimeControl::Continue)
    }

    pub(super) fn resolve_command_request<S: TerminalSurface>(
        &self,
        session: &S,
        request: CommandRequest,
    ) -> CommandRequest {
        CommandRequest {
            command: self.resolve_command(session, request.command),
            source: request.source,
        }
    }

    pub(super) fn resolve_command<S: TerminalSurface>(
        &self,
        session: &S,
        command: Command,
    ) -> Command {
        match command {
            Command::Pan {
                direction,
                amount: PanAmount::DefaultStep,
            } => Command::Pan {
                direction,
                amount: PanAmount::Cells(self.default_pan_step_cells(session)),
            },
            _ => command,
        }
    }

    fn default_pan_step_cells<S: TerminalSurface>(&self, session: &S) -> i32 {
        let Some(viewport) = Self::current_viewport(session) else {
            return 1;
        };
        i32::from((viewport.width.min(viewport.height) / 5).max(1))
    }

    fn handle_command_event<S>(
        &mut self,
        request: CommandRequest,
        runtime: &mut AppRuntime<S>,
        document: &mut ActiveDocument,
    ) -> AppResult<RuntimeControl>
    where
        S: TerminalSession,
    {
        let request = self.resolve_command_request(&runtime.session, request);
        if matches!(request.command, Command::ReloadDocument) {
            self.request_document_reload(
                runtime,
                document,
                DocumentReloadRequest::new(DocumentReloadReason::Manual),
            );
            if runtime
                .event_tx
                .send(DomainEvent::App(AppEvent::CommandExecuted {
                    id: request.command.command_id(),
                    outcome: CommandOutcome::Applied,
                }))
                .is_err()
            {
                return Ok(RuntimeControl::Break);
            }
            return Ok(RuntimeControl::Continue);
        }
        let state_before_command = self.state.clone();
        let previous_visible_pages = self
            .state
            .visible_page_slots(document.backend.page_count())
            .existing_pages();
        let view_policy = self.view_policy;
        let command_is_submit_search = matches!(request.command, Command::SubmitSearch { .. });
        let command_is_cancel_search = matches!(request.command, Command::CancelSearch);
        let dispatch = match self.interaction.dispatch_command(
            &mut self.state,
            view_policy,
            request,
            Arc::clone(&document.backend),
        ) {
            Ok(dispatch) => dispatch,
            Err(err) => {
                self.state.apply_notice_action(notice_action_for_error(err));
                self.request_redraw(runtime, RedrawReason::Command);
                return Ok(RuntimeControl::Continue);
            }
        };
        if command_is_submit_search {
            runtime.search_in_flight = dispatch.outcome == CommandOutcome::Applied
                && self.interaction.extensions.search().is_active();
        } else if command_is_cancel_search {
            runtime.search_in_flight = false;
        }
        for request in dispatch.follow_up_commands {
            if runtime
                .event_tx
                .send(DomainEvent::Command(request))
                .is_err()
            {
                return Ok(RuntimeControl::Break);
            }
        }
        for event in dispatch.emitted_events {
            if runtime.event_tx.send(DomainEvent::App(event)).is_err() {
                return Ok(RuntimeControl::Break);
            }
        }
        let palette_changed = self.interaction.apply_palette_requests(&mut self.state);
        if palette_changed {
            self.request_redraw(runtime, RedrawReason::StateChanged);
        }
        let current_visible_pages = self
            .state
            .visible_page_slots(document.backend.page_count())
            .existing_pages();
        if current_visible_pages != previous_visible_pages {
            self.interaction.sync_extensions_after_page_change(
                Arc::clone(&document.backend),
                current_visible_pages,
            );
        }
        if dispatch.lifecycle == CommandLifecycleEffect::Quit {
            match runtime.mode {
                RuntimeMode::Interactive { .. } => terminate_process_now(runtime),
                RuntimeMode::Headless => return Ok(RuntimeControl::Break),
            }
        }
        match dispatch.outcome {
            CommandOutcome::Applied => self.request_redraw(runtime, RedrawReason::Command),
            CommandOutcome::Noop => {
                if !palette_changed && self.state != state_before_command {
                    self.request_redraw(runtime, RedrawReason::Command);
                }
            }
        }
        Ok(RuntimeControl::Continue)
    }

    fn request_document_reload<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        document: &ActiveDocument,
        mut request: DocumentReloadRequest,
    ) where
        S: TerminalSurface,
    {
        if request.retry && request.generation < runtime.reload_generation {
            return;
        }
        if request.generation == 0 {
            runtime.reload_generation += 1;
            request.generation = runtime.reload_generation;
        }
        if !request.retry || matches!(request.reason, DocumentReloadReason::Manual) {
            runtime.reload_retry_attempts = 0;
        }
        if runtime.reload_in_flight {
            runtime.pending_reload = Some(request);
            return;
        }

        runtime.reload_in_flight = true;
        runtime.event_bus.start_document_reload(
            document.backend.path().to_path_buf(),
            request,
            runtime.event_tx.clone(),
        );
    }

    fn handle_document_reload_result<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        document: &mut ActiveDocument,
        reload: DocumentReloadResult,
    ) -> AppResult<()>
    where
        S: TerminalSurface,
    {
        runtime.reload_in_flight = false;
        if self.start_pending_document_reload(runtime, document) {
            return Ok(());
        }

        match reload.result {
            Ok(backend) => {
                if let Err(err) = self.apply_document_reload(runtime, document, backend) {
                    self.state
                        .set_error_notice(format!("Could not reload document: {err}"));
                    self.request_redraw(runtime, RedrawReason::AppEvent);
                }
            }
            Err(message) => {
                if matches!(reload.reason, DocumentReloadReason::Manual) {
                    self.state
                        .set_error_notice(format!("Could not reload document: {message}"));
                    self.request_redraw(runtime, RedrawReason::AppEvent);
                } else if self.schedule_file_reload_retry(runtime, reload.generation) {
                    return Ok(());
                } else {
                    self.state.set_warning_notice(format!(
                        "Could not reload changed document: {message}"
                    ));
                    self.request_redraw(runtime, RedrawReason::AppEvent);
                }
            }
        }

        self.start_pending_document_reload(runtime, document);
        Ok(())
    }

    fn start_pending_document_reload<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        document: &ActiveDocument,
    ) -> bool
    where
        S: TerminalSurface,
    {
        if let Some(request) = runtime.pending_reload.take() {
            self.request_document_reload(runtime, document, request);
            return true;
        }
        false
    }

    fn schedule_file_reload_retry<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        generation: u64,
    ) -> bool
    where
        S: TerminalSurface,
    {
        if generation < runtime.reload_generation {
            return true;
        }
        let Some(delay) = FILE_RELOAD_RETRY_DELAYS.get(usize::from(runtime.reload_retry_attempts))
        else {
            return false;
        };
        runtime.reload_retry_attempts += 1;
        runtime.event_bus.start_delayed_document_reload(
            DocumentReloadRequest::retry(DocumentReloadReason::FileChanged, generation),
            *delay,
            runtime.event_tx.clone(),
        );
        true
    }

    fn apply_document_reload<S>(
        &mut self,
        runtime: &mut AppRuntime<S>,
        document: &mut ActiveDocument,
        backend: SharedPdfBackend,
    ) -> AppResult<()>
    where
        S: TerminalSurface,
    {
        if backend.page_count() == 0 {
            return Err(AppError::invalid_argument("reloaded pdf has no pages"));
        }
        let old_doc_id = document.backend.doc_id();
        runtime.reload_retry_attempts = 0;
        document.replace(Arc::clone(&backend));
        let page_count = backend.page_count();
        self.state.current_page = self.state.current_page.min(page_count - 1);
        self.state.normalize_current_page(page_count);
        self.state.clear_reload_notice();
        self.state.clear_render_notice();

        self.render.runtime.l1_cache.remove_document(old_doc_id);
        self.render.presenter.reset_terminal_state();
        self.render.viewer_has_image = false;
        self.render.image_occluded_last_frame = false;
        runtime.render_worker =
            RenderWorker::spawn(Arc::clone(&backend), self.render_policy.worker_threads);

        let viewport = Self::current_viewport(&runtime.session);
        let visible_pages = self.state.visible_page_slots(page_count);
        let tracked_scale =
            self.compute_current_scale(backend.as_ref(), visible_pages.anchor_page, viewport);
        let mut render_actor = super::actors::RenderActor::new(
            visible_pages.anchor_page,
            self.state.zoom,
            tracked_scale,
        );
        self.render.runtime.reset_prefetch(
            backend.as_ref(),
            visible_pages.anchor_page,
            render_actor.nav_mut().intent(),
            tracked_scale,
        );
        runtime.render_actor = render_actor;
        self.interaction
            .reset_extensions_for_document_reload(&mut self.state, Arc::clone(&backend));
        runtime.search_in_flight = self.interaction.extensions.search().is_active();
        self.request_redraw(runtime, RedrawReason::StateChanged);
        Ok(())
    }

    pub(super) fn request_redraw<S>(&mut self, runtime: &mut AppRuntime<S>, reason: RedrawReason)
    where
        S: TerminalSurface,
    {
        runtime
            .ui_actor
            .request_redraw(&mut self.render.runtime.perf_stats, reason);
    }
}

#[cfg(test)]
mod tests;
