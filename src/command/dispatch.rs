use std::collections::VecDeque;

use crate::app::{AppState, Mode, NoticeAction, PaletteRequest};
use crate::backend::SharedPdfBackend;
use crate::config::ViewPolicy;
use crate::error::AppResult;
use crate::event::{AppEvent, HistoryOp, NavReason, PageGotoKind};
use crate::extension::ExtensionHost;
use crate::input::InputHistoryService;
use crate::palette::PaletteSessionController;

use super::catalog::{Command, CommandRequest, execute_registered_command};
use crate::condition::RuntimeConditionContext;

use super::effects::{CommandExecution, CommandLifecycleEffect};
use super::spec::{CommandPolicyContext, rejection_message_for_command};
use super::types::{CommandInvocationSource, CommandOutcome};

#[derive(Debug, Clone)]
pub struct CommandDispatchResult {
    pub outcome: CommandOutcome,
    pub emitted_events: Vec<AppEvent>,
    pub follow_up_commands: Vec<CommandRequest>,
    pub lifecycle: CommandLifecycleEffect,
}

pub struct CommandDispatchContext<'a> {
    pub backend: SharedPdfBackend,
    pub extension_host: &'a mut ExtensionHost,
    pub palette_session: &'a mut PaletteSessionController,
    pub palette_requests: &'a mut VecDeque<PaletteRequest>,
    pub input_history: &'a mut InputHistoryService,
}

pub(super) struct CommandExecContext<'a> {
    pub app: &'a mut AppState,
    pub view_policy: ViewPolicy,
    pub backend: SharedPdfBackend,
    pub extension_host: &'a mut ExtensionHost,
    pub palette_session: &'a mut PaletteSessionController,
}

impl CommandExecContext<'_> {
    pub(super) fn page_count(&self) -> usize {
        self.backend.page_count()
    }
}

fn apply_notice(app: &mut AppState, action: NoticeAction) {
    app.apply_notice_action(action);
}

fn rejection_notice(command: &Command, message: String) -> NoticeAction {
    match command {
        Command::NextSearchHit | Command::PrevSearchHit => NoticeAction::Keep,
        _ => NoticeAction::warning(message),
    }
}

pub fn dispatch_with_view_policy(
    app: &mut AppState,
    view_policy: ViewPolicy,
    cmd: Command,
    source: CommandInvocationSource,
    dispatch_ctx: CommandDispatchContext<'_>,
) -> AppResult<CommandDispatchResult> {
    let CommandDispatchContext {
        backend,
        extension_host,
        palette_session,
        palette_requests,
        input_history,
    } = dispatch_ctx;
    let command_id = cmd.command_id();
    let extensions = extension_host.ui_snapshot(app);
    let active_palette = palette_session.active_kind();
    let palette_input_empty = palette_session.active_input_is_empty();
    let ctx = CommandPolicyContext {
        source,
        runtime: RuntimeConditionContext::with_palette_input_empty(
            app.mode,
            active_palette,
            palette_input_empty,
            &extensions,
        ),
    };
    if let Some(message) = rejection_message_for_command(&cmd, &ctx) {
        apply_notice(app, rejection_notice(&cmd, message));
        let outcome = CommandOutcome::Noop;
        return Ok(CommandDispatchResult {
            outcome,
            emitted_events: vec![AppEvent::CommandExecuted {
                id: command_id,
                outcome,
            }],
            follow_up_commands: Vec::new(),
            lifecycle: CommandLifecycleEffect::None,
        });
    }

    let previous_page = app.current_page;
    let prev_mode = app.mode;
    let dispatched_command = cmd.clone();
    let execution = execute_registered_command(
        &mut CommandExecContext {
            app,
            view_policy,
            backend,
            extension_host: &mut *extension_host,
            palette_session: &mut *palette_session,
        },
        cmd,
    )?;
    let CommandExecution { outcome, effects } = execution;
    apply_notice(app, effects.notice);
    for record in effects.input_history_records {
        input_history.record(record);
    }
    palette_requests.extend(effects.palette_requests);

    let mut emitted_events = collect_transition_events(
        app,
        extension_host,
        previous_page,
        prev_mode,
        &dispatched_command,
        outcome,
    );
    emitted_events.push(AppEvent::CommandExecuted {
        id: command_id,
        outcome,
    });

    Ok(CommandDispatchResult {
        outcome,
        emitted_events,
        follow_up_commands: effects.follow_up_commands,
        lifecycle: effects.lifecycle,
    })
}

fn collect_transition_events(
    app: &mut AppState,
    extension_host: &ExtensionHost,
    prev_page: usize,
    prev_mode: Mode,
    command: &Command,
    outcome: CommandOutcome,
) -> Vec<AppEvent> {
    let mut events = Vec::new();
    if let Some(reason) = derive_nav_reason(command, extension_host) {
        let should_emit = match reason {
            NavReason::Search { .. } | NavReason::Outline { .. } => {
                outcome == CommandOutcome::Applied
            }
            _ => app.current_page != prev_page,
        };
        if should_emit {
            events.push(AppEvent::PageChanged {
                from: prev_page,
                to: app.current_page,
                reason,
            });
        }
    }

    if app.mode != prev_mode {
        events.push(AppEvent::ModeChanged {
            from: prev_mode,
            to: app.mode,
        });
    }
    events
}

fn derive_nav_reason(command: &Command, extension_host: &ExtensionHost) -> Option<NavReason> {
    match command {
        Command::NextPage | Command::PrevPage => Some(NavReason::Step),
        Command::FirstPage => Some(NavReason::PageGoto(PageGotoKind::First)),
        Command::LastPage => Some(NavReason::PageGoto(PageGotoKind::Last)),
        Command::GotoPage { .. } => Some(NavReason::PageGoto(PageGotoKind::Specific)),
        Command::PageLayoutSingle | Command::PageLayoutSpread { .. } => {
            Some(NavReason::LayoutNormalize)
        }
        Command::SearchResultGoto { .. } | Command::NextSearchHit | Command::PrevSearchHit => {
            Some(NavReason::Search {
                query: extension_host.search().query().to_string(),
            })
        }
        Command::HistoryBack => Some(NavReason::History(HistoryOp::Back)),
        Command::HistoryForward => Some(NavReason::History(HistoryOp::Forward)),
        Command::HistoryGoto { .. } => Some(NavReason::History(HistoryOp::Goto)),
        Command::OutlineGoto { title, .. } => Some(NavReason::Outline {
            title: title.clone(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use crate::app::scale::zoom_eq;
    use crate::app::{
        AppState, Mode, Notice, NoticeLevel, PaletteRequest, SpreadCoverPolicy, SpreadDirection,
    };
    use crate::backend::{PdfBackend, RgbaFrame, SharedPdfBackend, TextPage};
    use crate::command::{
        Command, CommandId, CommandInvocationSource, CommandLifecycleEffect, CommandOutcome,
        PanAmount, PanDirection, SearchMatcherKind, SpreadCoverPolicyArg,
    };
    use crate::config::ViewPolicy;
    use crate::event::{AppEvent, NavReason};
    use crate::extension::ExtensionHost;
    use crate::input::InputHistoryService;
    use crate::palette::{PaletteKind, PaletteSessionController};

    use super::{
        CommandDispatchContext, CommandDispatchResult, collect_transition_events,
        dispatch_with_view_policy,
    };

    struct StubBackend {
        path: PathBuf,
        doc_id: u64,
        page_count: usize,
    }

    impl StubBackend {
        fn new(page_count: usize) -> Self {
            Self {
                path: PathBuf::from("stub.pdf"),
                doc_id: 7,
                page_count,
            }
        }
    }

    impl PdfBackend for StubBackend {
        fn path(&self) -> &Path {
            &self.path
        }

        fn doc_id(&self) -> u64 {
            self.doc_id
        }

        fn page_count(&self) -> usize {
            self.page_count
        }

        fn page_dimensions(&self, _page: usize) -> crate::error::AppResult<(f32, f32)> {
            Ok((612.0, 792.0))
        }

        fn render_page(&self, _page: usize, _scale: f32) -> crate::error::AppResult<RgbaFrame> {
            Ok(RgbaFrame {
                width: 1,
                height: 1,
                pixels: vec![0; 4].into(),
            })
        }
        fn extract_text_page(&self, _page: usize) -> crate::error::AppResult<TextPage> {
            Ok(TextPage {
                width_pt: 612.0,
                height_pt: 792.0,
                glyphs: Vec::new(),
                dropped_glyphs: 0,
            })
        }

        fn extract_outline(&self) -> crate::error::AppResult<Vec<crate::backend::OutlineNode>> {
            Ok(Vec::new())
        }
    }

    fn dispatch(
        app: &mut AppState,
        cmd: Command,
        source: CommandInvocationSource,
        backend: SharedPdfBackend,
        extension_host: &mut ExtensionHost,
        palette_requests: &mut VecDeque<PaletteRequest>,
    ) -> crate::error::AppResult<CommandDispatchResult> {
        let mut session = PaletteSessionController::default();
        let mut history = InputHistoryService::default();
        dispatch_with_view_policy(
            app,
            ViewPolicy::default(),
            cmd,
            source,
            CommandDispatchContext {
                backend,
                extension_host,
                palette_session: &mut session,
                palette_requests,
                input_history: &mut history,
            },
        )
    }

    fn test_extension_host() -> ExtensionHost {
        let mut host = ExtensionHost::new();
        let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
        host.start_workers(event_tx);
        host
    }

    fn new_zoom_test_fixture() -> (SharedPdfBackend, ExtensionHost, VecDeque<PaletteRequest>) {
        (
            Arc::new(StubBackend::new(3)) as SharedPdfBackend,
            test_extension_host(),
            VecDeque::new(),
        )
    }

    #[test]
    fn dispatch_quit_requests_quit_and_emits_command_executed() {
        let mut app = AppState::default();
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut palette_requests = VecDeque::new();

        let result = dispatch(
            &mut app,
            Command::Quit,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert_eq!(result.outcome, CommandOutcome::Applied);
        assert_eq!(result.lifecycle, CommandLifecycleEffect::Quit);
        assert_eq!(
            result.emitted_events,
            vec![AppEvent::CommandExecuted {
                id: CommandId::Quit,
                outcome: CommandOutcome::Applied,
            }]
        );
    }

    #[test]
    fn dispatch_next_page_emits_page_changed_and_command_executed() {
        let mut app = AppState::default();
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut palette_requests = VecDeque::new();

        let result = dispatch(
            &mut app,
            Command::NextPage,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert_eq!(result.outcome, CommandOutcome::Applied);
        assert_eq!(result.emitted_events.len(), 2);
        assert!(matches!(
            result.emitted_events[0],
            AppEvent::PageChanged {
                from: 0,
                to: 1,
                reason: NavReason::Step
            }
        ));
        assert!(matches!(
            result.emitted_events[1],
            AppEvent::CommandExecuted {
                id: CommandId::NextPage,
                outcome: CommandOutcome::Applied
            }
        ));
    }

    #[test]
    fn dispatch_zoom_step_commands_follow_ladder_and_warn_at_bounds() {
        let mut app = AppState {
            zoom: 1.0,
            ..AppState::default()
        };
        let (backend, mut host, mut palette_requests) = new_zoom_test_fixture();

        let zoom_in = dispatch(
            &mut app,
            Command::ZoomIn,
            CommandInvocationSource::Binding,
            Arc::clone(&backend),
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert!(zoom_eq(app.zoom, 1.1));
        assert_eq!(zoom_in.outcome, CommandOutcome::Applied);

        let zoom_out = dispatch(
            &mut app,
            Command::ZoomOut,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert!(zoom_eq(app.zoom, 1.0));
        assert_eq!(zoom_out.outcome, CommandOutcome::Applied);

        let cases = [
            (
                4.0,
                Command::ZoomIn,
                4.0,
                CommandOutcome::Noop,
                Some("maximum zoom is 4.00x"),
            ),
            (
                0.25,
                Command::ZoomOut,
                0.25,
                CommandOutcome::Noop,
                Some("minimum zoom is 0.25x"),
            ),
            (3.9997, Command::ZoomIn, 4.0, CommandOutcome::Applied, None),
            (
                0.2503,
                Command::ZoomOut,
                0.25,
                CommandOutcome::Applied,
                None,
            ),
        ];

        for (initial_zoom, cmd, expected_zoom, expected_outcome, expected_warning) in cases {
            let mut app = AppState {
                zoom: initial_zoom,
                ..AppState::default()
            };
            let (backend, mut host, mut palette_requests) = new_zoom_test_fixture();

            let result = dispatch(
                &mut app,
                cmd,
                CommandInvocationSource::Binding,
                backend,
                &mut host,
                &mut palette_requests,
            )
            .expect("dispatch should succeed");

            assert!(zoom_eq(app.zoom, expected_zoom));
            assert_eq!(result.outcome, expected_outcome);
            assert_eq!(
                app.notice,
                expected_warning.map(|message| Notice {
                    level: NoticeLevel::Warning,
                    message: message.to_string(),
                })
            );
        }
    }

    #[test]
    fn dispatch_zoom_reset_restores_default_zoom_and_pan() {
        let mut app = AppState {
            zoom: 2.0,
            pan_x: 4,
            pan_y: -3,
            ..AppState::default()
        };
        let (backend, mut host, mut palette_requests) = new_zoom_test_fixture();

        let result = dispatch(
            &mut app,
            Command::ZoomReset,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert!(zoom_eq(app.zoom, 1.0));
        assert_eq!(app.pan_x, 0);
        assert_eq!(app.pan_y, 0);
        assert_eq!(result.outcome, CommandOutcome::Applied);
        assert_eq!(result.emitted_events.len(), 1);
        assert!(matches!(
            result.emitted_events[0],
            AppEvent::CommandExecuted {
                id: CommandId::ZoomReset,
                outcome: CommandOutcome::Applied
            }
        ));
    }

    #[test]
    fn dispatch_pan_applies_explicit_cell_amount() {
        let mut app = AppState::default();
        let (backend, mut host, mut palette_requests) = new_zoom_test_fixture();

        let result = dispatch(
            &mut app,
            Command::Pan {
                direction: PanDirection::Right,
                amount: PanAmount::Cells(3),
            },
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert_eq!(app.pan_x, 3);
        assert_eq!(app.pan_y, 0);
        assert_eq!(result.outcome, CommandOutcome::Applied);
    }

    #[test]
    fn dispatch_set_zoom_clamps_to_bounds_and_warns() {
        let cases = [
            (
                4.0,
                10.0,
                4.0,
                CommandOutcome::Noop,
                "maximum zoom is 4.00x",
            ),
            (
                1.0,
                4.0004,
                4.0,
                CommandOutcome::Applied,
                "maximum zoom is 4.00x",
            ),
            (
                1.0,
                0.1,
                0.25,
                CommandOutcome::Applied,
                "minimum zoom is 0.25x",
            ),
            (
                1.0,
                0.2497,
                0.25,
                CommandOutcome::Applied,
                "minimum zoom is 0.25x",
            ),
        ];

        for (initial_zoom, requested_zoom, expected_zoom, expected_outcome, expected_message) in
            cases
        {
            let mut app = AppState {
                zoom: initial_zoom,
                ..AppState::default()
            };
            let (backend, mut host, mut palette_requests) = new_zoom_test_fixture();

            let result = dispatch(
                &mut app,
                Command::SetZoom {
                    value: requested_zoom,
                },
                CommandInvocationSource::CommandPaletteInput,
                backend,
                &mut host,
                &mut palette_requests,
            )
            .expect("dispatch should succeed");

            assert!(zoom_eq(app.zoom, expected_zoom));
            assert_eq!(result.outcome, expected_outcome);
            assert_eq!(
                app.notice,
                Some(Notice {
                    level: NoticeLevel::Warning,
                    message: expected_message.to_string(),
                })
            );
        }
    }

    #[test]
    fn dispatch_palette_submit_closes_palette_and_queues_follow_up() {
        let mut app = AppState {
            mode: Mode::Palette,
            ..AppState::default()
        };
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut session = PaletteSessionController::default();
        let extensions = host.ui_snapshot(&app);
        session
            .open(
                &app,
                &extensions,
                PaletteKind::Command,
                crate::palette::PaletteOpenOptions::default(),
                None,
            )
            .expect("command palette should open");
        let mut palette_requests = VecDeque::new();
        let mut history = InputHistoryService::default();

        let command_result = dispatch_with_view_policy(
            &mut app,
            ViewPolicy::default(),
            Command::PaletteSubmit,
            CommandInvocationSource::Binding,
            CommandDispatchContext {
                backend: Arc::clone(&backend),
                extension_host: &mut host,
                palette_session: &mut session,
                palette_requests: &mut palette_requests,
                input_history: &mut history,
            },
        )
        .expect("palette submit should dispatch");

        assert_eq!(command_result.outcome, CommandOutcome::Applied);
        assert_eq!(app.mode, Mode::Normal);
        assert!(session.active_kind().is_none());
        assert!(matches!(
            command_result.follow_up_commands.as_slice(),
            [request]
                if request.command == Command::NextPage
                    && request.source == CommandInvocationSource::CommandPaletteInput
        ));

        app.mode = Mode::Palette;
        let extensions = host.ui_snapshot(&app);
        session
            .open(
                &app,
                &extensions,
                PaletteKind::Search,
                crate::palette::PaletteOpenOptions::default(),
                None,
            )
            .expect("search palette should open");
        session
            .insert_text(&app, &extensions, "needle")
            .expect("search input should be inserted");

        let search_result = dispatch_with_view_policy(
            &mut app,
            ViewPolicy::default(),
            Command::PaletteSubmit,
            CommandInvocationSource::Binding,
            CommandDispatchContext {
                backend,
                extension_host: &mut host,
                palette_session: &mut session,
                palette_requests: &mut palette_requests,
                input_history: &mut history,
            },
        )
        .expect("palette submit should dispatch");

        assert_eq!(search_result.outcome, CommandOutcome::Applied);
        assert_eq!(app.mode, Mode::Normal);
        assert!(session.active_kind().is_none());
        assert!(matches!(
            search_result.follow_up_commands.as_slice(),
            [request]
                if matches!(request.command, Command::SubmitSearch { .. })
                    && request.source == CommandInvocationSource::Internal
        ));
    }

    #[test]
    fn dispatch_help_mode_open_scroll_and_close_transitions() {
        let mut app = AppState::default();
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut palette_requests = VecDeque::new();

        let opened = dispatch(
            &mut app,
            Command::OpenHelp,
            CommandInvocationSource::Binding,
            Arc::clone(&backend),
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert_eq!(app.mode, Mode::Help);
        assert_eq!(opened.outcome, CommandOutcome::Applied);
        assert_eq!(opened.emitted_events.len(), 2);
        assert!(matches!(
            opened.emitted_events[0],
            AppEvent::ModeChanged {
                from: Mode::Normal,
                to: Mode::Help
            }
        ));
        assert!(matches!(
            opened.emitted_events[1],
            AppEvent::CommandExecuted {
                id: CommandId::OpenHelp,
                outcome: CommandOutcome::Applied
            }
        ));

        let down = dispatch(
            &mut app,
            Command::HelpScrollDown,
            CommandInvocationSource::Binding,
            Arc::clone(&backend),
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert_eq!(app.help_scroll, 1);
        assert_eq!(down.outcome, CommandOutcome::Applied);
        assert!(matches!(
            down.emitted_events.as_slice(),
            [AppEvent::CommandExecuted {
                id: CommandId::HelpScrollDown,
                outcome: CommandOutcome::Applied
            }]
        ));

        let up = dispatch(
            &mut app,
            Command::HelpScrollUp,
            CommandInvocationSource::Binding,
            Arc::clone(&backend),
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert_eq!(app.help_scroll, 0);
        assert_eq!(up.outcome, CommandOutcome::Applied);
        assert!(matches!(
            up.emitted_events.as_slice(),
            [AppEvent::CommandExecuted {
                id: CommandId::HelpScrollUp,
                outcome: CommandOutcome::Applied
            }]
        ));

        app.help_scroll = 3;
        let closed = dispatch(
            &mut app,
            Command::CloseHelp,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.help_scroll, 0);
        assert_eq!(closed.outcome, CommandOutcome::Applied);
        assert_eq!(closed.emitted_events.len(), 2);
        assert!(matches!(
            closed.emitted_events[0],
            AppEvent::ModeChanged {
                from: Mode::Help,
                to: Mode::Normal
            }
        ));
        assert!(matches!(
            closed.emitted_events[1],
            AppEvent::CommandExecuted {
                id: CommandId::CloseHelp,
                outcome: CommandOutcome::Applied
            }
        ));
    }

    #[test]
    fn dispatch_cancel_clears_active_search() {
        let mut app = AppState::default();
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut palette_requests = VecDeque::new();

        host.search_mut()
            .submit(
                &mut app,
                Arc::clone(&backend),
                "needle".to_string(),
                SearchMatcherKind::ContainsInsensitive,
            )
            .expect("submit-search should succeed");
        assert!(host.ui_snapshot(&app).search.active);

        let result = dispatch(
            &mut app,
            Command::CancelSearch,
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert_eq!(result.outcome, CommandOutcome::Applied);
        assert_eq!(result.emitted_events.len(), 1);
        assert!(!host.ui_snapshot(&app).search.active);
        assert_eq!(app.notice, None);
        assert!(palette_requests.is_empty());
    }

    #[test]
    fn dispatch_set_page_layout_emits_layout_normalize_when_anchor_changes() {
        let mut app = AppState {
            current_page: 3,
            ..AppState::default()
        };
        let backend = Arc::new(StubBackend::new(8)) as SharedPdfBackend;
        let mut host = test_extension_host();
        let mut palette_requests = VecDeque::new();

        let result = dispatch(
            &mut app,
            Command::PageLayoutSpread {
                direction: None,
                cover_policy: None,
            },
            CommandInvocationSource::Binding,
            backend,
            &mut host,
            &mut palette_requests,
        )
        .expect("dispatch should succeed");

        assert_eq!(result.outcome, CommandOutcome::Applied);
        assert_eq!(result.emitted_events.len(), 2);
        assert!(matches!(
            result.emitted_events[0],
            AppEvent::PageChanged {
                from: 3,
                to: 2,
                reason: NavReason::LayoutNormalize
            }
        ));
    }

    #[test]
    fn dispatch_page_layout_spread_applies_explicit_and_policy_default_args() {
        let cases = [
            (
                AppState {
                    current_page: 1,
                    page_layout_mode: crate::app::PageLayoutMode::Spread,
                    spread_cover_policy: SpreadCoverPolicy::Cover,
                    ..AppState::default()
                },
                ViewPolicy::default(),
                Command::PageLayoutSpread {
                    direction: None,
                    cover_policy: None,
                },
                SpreadDirection::Ltr,
                SpreadCoverPolicy::Paired,
                0,
            ),
            (
                AppState::default(),
                ViewPolicy::default(),
                Command::PageLayoutSpread {
                    direction: None,
                    cover_policy: Some(SpreadCoverPolicyArg::Cover),
                },
                SpreadDirection::Ltr,
                SpreadCoverPolicy::Cover,
                0,
            ),
            (
                AppState {
                    spread_direction: SpreadDirection::Ltr,
                    spread_cover_policy: SpreadCoverPolicy::Paired,
                    ..AppState::default()
                },
                ViewPolicy {
                    spread_direction: SpreadDirection::Rtl,
                    spread_cover: SpreadCoverPolicy::Cover,
                    ..ViewPolicy::default()
                },
                Command::PageLayoutSpread {
                    direction: None,
                    cover_policy: None,
                },
                SpreadDirection::Rtl,
                SpreadCoverPolicy::Cover,
                0,
            ),
        ];

        for (
            mut app,
            view_policy,
            command,
            expected_direction,
            expected_cover_policy,
            expected_page,
        ) in cases
        {
            let backend = Arc::new(StubBackend::new(8)) as SharedPdfBackend;
            let mut host = test_extension_host();
            let mut session = PaletteSessionController::default();
            let mut palette_requests = VecDeque::new();
            let mut history = InputHistoryService::default();

            let result = dispatch_with_view_policy(
                &mut app,
                view_policy,
                command,
                CommandInvocationSource::Binding,
                CommandDispatchContext {
                    backend,
                    extension_host: &mut host,
                    palette_session: &mut session,
                    palette_requests: &mut palette_requests,
                    input_history: &mut history,
                },
            )
            .expect("dispatch should succeed");

            assert_eq!(result.outcome, CommandOutcome::Applied);
            assert_eq!(app.spread_direction, expected_direction);
            assert_eq!(app.spread_cover_policy, expected_cover_policy);
            assert_eq!(app.current_page, expected_page);
        }
    }

    #[test]
    fn collect_transition_events_emits_search_and_outline_reasons_when_applied() {
        let mut search_app = AppState::default();
        let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
        let mut host = test_extension_host();
        host.search_mut()
            .submit(
                &mut search_app,
                backend,
                "needle".to_string(),
                SearchMatcherKind::ContainsInsensitive,
            )
            .expect("submit-search should succeed");

        let search_events = collect_transition_events(
            &mut search_app,
            &host,
            0,
            Mode::Normal,
            &Command::NextSearchHit,
            CommandOutcome::Applied,
        );
        assert_eq!(search_events.len(), 1);
        assert!(matches!(
            &search_events[0],
            AppEvent::PageChanged {
                from: 0,
                to: 0,
                reason: NavReason::Search { query }
            } if query == "needle"
        ));

        for (from, to) in [(1, 4), (0, 0)] {
            let mut outline_app = AppState {
                current_page: to,
                ..AppState::default()
            };
            let outline_events = collect_transition_events(
                &mut outline_app,
                &host,
                from,
                Mode::Normal,
                &Command::OutlineGoto {
                    page: to,
                    title: "Section".to_string(),
                },
                CommandOutcome::Applied,
            );
            assert_eq!(outline_events.len(), 1);
            assert!(matches!(
                &outline_events[0],
                AppEvent::PageChanged {
                    from: event_from,
                    to: event_to,
                    reason: NavReason::Outline { title }
                } if *event_from == from && *event_to == to && title == "Section"
            ));
        }
    }

    #[test]
    fn dispatch_rejects_disallowed_commands_as_noop_with_expected_notice() {
        let cases = [
            (Command::PaletteSelectNext, Some("active palette")),
            (
                Command::HelpScrollDown,
                Some("help-scroll-down is unavailable outside help"),
            ),
            (
                Command::SubmitSearch {
                    query: "needle".to_string(),
                    matcher: SearchMatcherKind::ContainsInsensitive,
                },
                Some("submit-search is an internal command and cannot be invoked directly"),
            ),
            (Command::NextSearchHit, None),
        ];

        for (command, expected_notice_substring) in cases {
            let mut app = AppState::default();
            let backend = Arc::new(StubBackend::new(3)) as SharedPdfBackend;
            let mut host = test_extension_host();
            let mut palette_requests = VecDeque::new();

            let result = dispatch(
                &mut app,
                command,
                CommandInvocationSource::Binding,
                backend,
                &mut host,
                &mut palette_requests,
            )
            .expect("policy rejection should be reported as noop");

            assert_eq!(result.outcome, CommandOutcome::Noop);
            match expected_notice_substring {
                Some(substring) => {
                    let notice = app.notice.as_ref().expect("warning notice should be set");
                    assert_eq!(notice.level, NoticeLevel::Warning);
                    assert!(
                        notice.message.contains(substring),
                        "expected notice {:?} to contain {:?}",
                        notice.message,
                        substring
                    );
                }
                None => assert_eq!(app.notice, None),
            }
        }
    }
}
