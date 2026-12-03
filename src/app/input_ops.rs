use crossterm::event::KeyEvent;

use crate::backend::SharedPdfBackend;
use crate::command::{
    Command, CommandDispatchContext, CommandDispatchResult, CommandInvocationSource,
    CommandRequest, dispatch_with_view_policy,
};
use crate::condition::RuntimeConditionContext;
use crate::config::ViewPolicy;
use crate::error::AppResult;
use crate::event::AppEvent;
use crate::extension::{ExtensionUiSnapshot, ExtensionWorkerEvent};
use crate::input::sequence::{KeyBindingContext, SequenceResolution};
use crate::palette::PaletteView;

use super::core::InteractionSubsystem;
use super::state::{AppState, Mode, PaletteRequest};

#[derive(Debug, Clone, Default)]
pub(crate) struct KeyEventOutcome {
    pub redraw: bool,
    pub commands: Vec<CommandRequest>,
}

impl InteractionSubsystem {
    pub(crate) fn handle_key_event(
        &mut self,
        state: &mut AppState,
        key: KeyEvent,
    ) -> AppResult<KeyEventOutcome> {
        Ok(self.handle_key_binding(state, key))
    }

    fn handle_key_binding(&mut self, state: &mut AppState, key: KeyEvent) -> KeyEventOutcome {
        let extensions = self.extensions.ui_snapshot(state);
        let ctx = self.key_binding_context(state, &extensions);
        let resolution = self.sequences.handle_key_in_context(ctx, key);
        Self::sequence_outcome(resolution, CommandInvocationSource::Binding, false)
    }

    fn key_binding_context<'a>(
        &self,
        state: &AppState,
        extensions: &'a ExtensionUiSnapshot,
    ) -> KeyBindingContext<'a> {
        let active_palette = self.palette.session.active_kind();
        let palette_input_empty = self.palette.session.active_input_is_empty();

        KeyBindingContext {
            runtime: RuntimeConditionContext::with_palette_input_empty(
                state.mode,
                active_palette,
                palette_input_empty,
                extensions,
            ),
        }
    }

    pub(crate) fn start_extension_workers(
        &mut self,
        event_tx: tokio::sync::mpsc::UnboundedSender<ExtensionWorkerEvent>,
    ) {
        self.extensions.start_workers(event_tx);
    }

    pub(crate) fn handle_extension_worker_events(
        &mut self,
        state: &mut AppState,
        events: Vec<ExtensionWorkerEvent>,
    ) -> bool {
        self.extensions.handle_worker_events(events, state)
    }

    pub(crate) fn prepare_extensions_for_document(&mut self, backend: SharedPdfBackend) {
        self.extensions.on_document_opened(backend);
    }

    pub(crate) fn reset_extensions_for_document_reload(
        &mut self,
        state: &mut AppState,
        backend: SharedPdfBackend,
    ) {
        self.extensions.on_document_reloaded(state, backend);
    }

    pub(crate) fn sync_extensions_after_page_change(
        &mut self,
        backend: SharedPdfBackend,
        visible_pages: [Option<usize>; 2],
    ) {
        self.extensions
            .on_visible_pages_changed(backend, visible_pages);
    }

    pub(crate) fn palette_view(&self) -> Option<PaletteView> {
        self.palette.session.view()
    }

    pub(crate) fn pending_sequence_status(&self) -> Option<String> {
        self.sequences
            .pending_display()
            .map(|pending| format!("keys {pending}"))
    }

    pub(crate) fn flush_sequence_timeout(&mut self, state: &AppState) -> KeyEventOutcome {
        let extensions = self.extensions.ui_snapshot(state);
        let ctx = self.key_binding_context(state, &extensions);
        let resolution = self.sequences.flush_timeout(ctx);
        Self::sequence_outcome(resolution, CommandInvocationSource::Binding, true)
    }

    pub(crate) fn apply_palette_requests(&mut self, state: &mut AppState) -> bool {
        let mut changed = false;
        while let Some(request) = self.palette.pending_requests.pop_front() {
            match request {
                PaletteRequest::Open { kind, options } => {
                    let extensions = self.extensions.ui_snapshot(state);
                    match self.palette.session.open(
                        state,
                        &extensions,
                        kind,
                        options,
                        self.history.snapshot_for_palette(kind),
                    ) {
                        Ok(()) => {
                            changed |= state.mode != Mode::Palette;
                            state.mode = Mode::Palette;
                        }
                        Err(err) => {
                            state.set_error_notice(format!("failed to open palette: {err}"));
                        }
                    }
                }
                PaletteRequest::Close => {
                    if self.palette.session.close() {
                        changed |= state.mode != Mode::Normal;
                        state.mode = Mode::Normal;
                    }
                }
            }
        }
        if changed {
            self.reconcile_sequences(state);
        }

        changed
    }

    pub(crate) fn dispatch_command(
        &mut self,
        state: &mut AppState,
        view_policy: ViewPolicy,
        request: CommandRequest,
        backend: SharedPdfBackend,
    ) -> AppResult<CommandDispatchResult> {
        let result = dispatch_with_view_policy(
            state,
            view_policy,
            request.command,
            request.source,
            CommandDispatchContext {
                backend,
                extension_host: &mut self.extensions,
                palette_session: &mut self.palette.session,
                palette_requests: &mut self.palette.pending_requests,
                input_history: &mut self.history,
            },
        );
        self.reconcile_sequences(state);
        result
    }

    pub(crate) fn handle_app_event(&mut self, state: &mut AppState, event: &AppEvent) {
        self.extensions.handle_event(event, state);
    }

    fn reconcile_sequences(&mut self, state: &AppState) {
        let extensions = self.extensions.ui_snapshot(state);
        let ctx = self.key_binding_context(state, &extensions);
        self.sequences.reconcile(ctx);
    }

    fn command_redraw(command: &Command, redraw_on_dispatch: bool) -> bool {
        redraw_on_dispatch || matches!(command, Command::OpenHelp)
    }

    fn sequence_outcome(
        resolution: SequenceResolution,
        source: CommandInvocationSource,
        redraw_on_dispatch: bool,
    ) -> KeyEventOutcome {
        match resolution {
            SequenceResolution::Noop => KeyEventOutcome::default(),
            SequenceResolution::Pending | SequenceResolution::Cleared => KeyEventOutcome {
                redraw: true,
                commands: Vec::new(),
            },
            SequenceResolution::DispatchThen {
                first,
                next,
                redraw,
            } => {
                // `DispatchThen` represents "commit the pending sequence, then keep
                // processing the latest key" without dropping input.
                let first_redraw = Self::command_redraw(&first, redraw_on_dispatch);
                let mut outcome = Self::sequence_outcome(*next, source, redraw_on_dispatch);
                outcome.redraw |= redraw || first_redraw;
                outcome
                    .commands
                    .insert(0, CommandRequest::new(first, source));
                outcome
            }
            SequenceResolution::Dispatch(command) => {
                let redraw = Self::command_redraw(&command, redraw_on_dispatch);
                KeyEventOutcome {
                    redraw,
                    commands: vec![CommandRequest::new(command, source)],
                }
            }
            SequenceResolution::DispatchWithRedraw(command) => KeyEventOutcome {
                redraw: true,
                commands: vec![CommandRequest::new(command, source)],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::{AppState, Mode, PaletteRequest};
    use crate::backend::test_support::{build_pdf, unique_temp_path};
    use crate::backend::{HayroPdfBackend, SharedPdfBackend};
    use crate::command::{Command, CommandInvocationSource, CommandRequest};
    use crate::condition::{ConditionExpr, RuntimeCondition};
    use crate::config::ViewPolicy;
    use crate::input::sequence::SequenceRegistry;
    use crate::input::shortcut::ShortcutKey;
    use crate::palette::PaletteKind;

    use super::super::core::InteractionSubsystem;

    fn test_pdf_backend() -> SharedPdfBackend {
        let file = unique_temp_path(".pdf");
        fs::write(&file, build_pdf(&["page"])).expect("test pdf should be created");
        let backend = HayroPdfBackend::open(&file).expect("backend should open");
        fs::remove_file(&file).expect("test pdf should be removed");
        Arc::new(backend)
    }

    fn binding(command: Command) -> CommandRequest {
        CommandRequest::new(command, CommandInvocationSource::Binding)
    }

    #[test]
    fn key_bindings_resolve_with_mode_and_command_redraw_rules() {
        let mut interaction = InteractionSubsystem::default();

        let mut normal = AppState::default();
        let quit = interaction
            .handle_key_event(
                &mut normal,
                KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            )
            .expect("quit key should be handled");
        assert_eq!(quit.commands, vec![binding(Command::Quit)]);
        assert!(!quit.redraw);

        let help = interaction
            .handle_key_event(
                &mut normal,
                KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
            )
            .expect("help key should be handled");
        assert_eq!(help.commands, vec![binding(Command::OpenHelp)]);
        assert!(help.redraw);

        let mut help_state = AppState {
            mode: Mode::Help,
            ..AppState::default()
        };
        for (code, expected) in [
            (KeyCode::Char('j'), Command::HelpScrollDown),
            (KeyCode::Char('k'), Command::HelpScrollUp),
            (KeyCode::Esc, Command::CloseHelp),
        ] {
            let outcome = interaction
                .handle_key_event(&mut help_state, KeyEvent::new(code, KeyModifiers::NONE))
                .expect("help key should be handled");
            assert_eq!(outcome.commands, vec![binding(expected)]);
            assert!(!outcome.redraw);
        }
    }

    #[test]
    fn key_binding_context_threads_active_palette_kind_and_input_history_capability() {
        for (kind, expected) in [
            (PaletteKind::Command, Command::PaletteInputHistoryOlder),
            (PaletteKind::Outline, Command::PaletteSelectPrev),
        ] {
            let mut interaction = InteractionSubsystem::default();
            let mut state = AppState::default();
            interaction
                .palette
                .pending_requests
                .push_back(PaletteRequest::Open {
                    kind,
                    options: crate::palette::PaletteOpenOptions::default(),
                });
            assert!(interaction.apply_palette_requests(&mut state));

            let outcome = interaction
                .handle_key_event(&mut state, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE))
                .expect("palette key should be handled");
            assert_eq!(outcome.commands, vec![binding(expected)]);
        }
    }

    #[test]
    fn sequence_resolution_maps_pending_dispatch_and_clear_to_key_event_outcome() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('j')],
                Command::NextPage,
            )
            .expect("followup binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('z'), ShortcutKey::char('z')],
                Command::ZoomReset,
            )
            .expect("prefix-only binding should register");
        let mut interaction = InteractionSubsystem::with_sequence_registry(registry);
        let mut state = AppState::default();

        let pending = interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            )
            .expect("prefix key should be handled");
        assert!(pending.redraw);
        assert!(pending.commands.is_empty());
        assert_eq!(
            interaction.pending_sequence_status().as_deref(),
            Some("keys g")
        );

        let mismatch_dispatch = interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            )
            .expect("mismatch after exact match should dispatch both");
        assert!(mismatch_dispatch.redraw);
        assert_eq!(
            mismatch_dispatch.commands,
            vec![binding(Command::FirstPage), binding(Command::NextPage)]
        );
        assert_eq!(interaction.pending_sequence_status(), None);

        interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
            )
            .expect("prefix-only key should be captured");
        let reprocessed = interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            )
            .expect("followup after prefix-only mismatch should dispatch");
        assert!(reprocessed.redraw);
        assert_eq!(reprocessed.commands, vec![binding(Command::NextPage)]);

        interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
            )
            .expect("prefix-only key should be captured");
        let cleared = interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            )
            .expect("unbound key should clear pending sequence");
        assert!(cleared.redraw);
        assert!(cleared.commands.is_empty());
        assert_eq!(interaction.pending_sequence_status(), None);
    }

    #[test]
    fn flush_sequence_timeout_dispatches_expired_command_with_redraw() {
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("single-key binding should register");
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::LastPage,
            )
            .expect("multi-key binding should register");
        let mut interaction =
            InteractionSubsystem::with_sequence_registry_and_timeout(registry, Duration::ZERO);
        let mut state = AppState::default();

        interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            )
            .expect("first key should be captured");

        let flushed = interaction.flush_sequence_timeout(&state);
        assert_eq!(flushed.commands, vec![binding(Command::FirstPage)]);
        assert!(flushed.redraw);
        assert_eq!(interaction.pending_sequence_status(), None);
    }

    #[test]
    fn mode_transition_reconciles_pending_sequences_against_new_context() {
        let backend = test_pdf_backend();
        let mut registry = SequenceRegistry::new();
        registry
            .register_exact(
                ConditionExpr::Always,
                &[ShortcutKey::char('g'), ShortcutKey::char('g')],
                Command::FirstPage,
            )
            .expect("global multi-key binding should register");
        registry
            .register_exact(
                ConditionExpr::All(&[RuntimeCondition::ModeIs(Mode::Normal)]),
                &[ShortcutKey::char('z'), ShortcutKey::char('z')],
                Command::ZoomReset,
            )
            .expect("normal-only multi-key binding should register");

        // Normal-only pending sequence is cleared when leaving Normal mode.
        let mut interaction = InteractionSubsystem::with_sequence_registry(registry.clone());
        let mut state = AppState::default();
        interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
            )
            .expect("normal prefix should be captured");
        assert_eq!(
            interaction.pending_sequence_status().as_deref(),
            Some("keys z")
        );
        interaction
            .dispatch_command(
                &mut state,
                ViewPolicy::default(),
                binding(Command::OpenHelp),
                Arc::clone(&backend),
            )
            .expect("open help should dispatch");
        assert_eq!(state.mode, Mode::Help);
        assert_eq!(interaction.pending_sequence_status(), None);

        // Global pending sequence remains enabled across mode transitions.
        let mut interaction = InteractionSubsystem::with_sequence_registry(registry);
        let mut state = AppState::default();
        interaction
            .handle_key_event(
                &mut state,
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            )
            .expect("global prefix should be captured");
        interaction
            .dispatch_command(
                &mut state,
                ViewPolicy::default(),
                binding(Command::OpenHelp),
                backend,
            )
            .expect("open help should dispatch");
        assert_eq!(state.mode, Mode::Help);
        assert_eq!(
            interaction.pending_sequence_status().as_deref(),
            Some("keys g")
        );
    }
}
