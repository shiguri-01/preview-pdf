use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Size;
use tokio::runtime::Builder;

use crate::app::App;
use crate::app::core::InteractionSubsystem;
use crate::app::runtime::{ActiveDocument, RuntimeControl, RuntimeEvent};
use crate::app::terminal_session::{TerminalSession, TerminalSurface};
use crate::app::{
    RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeMetricsSnapshot,
    RuntimeObservation,
};
use crate::backend::test_support::{build_pdf, unique_temp_path};
use crate::backend::{
    HayroPdfBackend, OutlineNode, PdfBackend, RgbaFrame, SharedPdfBackend, TextPage,
};
use crate::command::{Command, CommandInvocationSource, CommandRequest, PanAmount, PanDirection};
use crate::condition::ConditionExpr;
use crate::config::AppOptions;
use crate::error::{AppError, AppResult};
use crate::event::{
    DocumentReloadReason, DocumentReloadRequest, DocumentReloadResult, DomainEvent,
};
use crate::input::sequence::SequenceRegistry;
use crate::input::shortcut::ShortcutKey;

struct StubSession {
    size: Size,
    restore_count: Option<Arc<AtomicUsize>>,
}

impl StubSession {
    fn new(width: u16, height: u16) -> Self {
        Self {
            size: Size::new(width, height),
            restore_count: None,
        }
    }

    fn with_restore_count(width: u16, height: u16, restore_count: Arc<AtomicUsize>) -> Self {
        Self {
            size: Size::new(width, height),
            restore_count: Some(restore_count),
        }
    }
}

impl TerminalSurface for StubSession {
    fn size(&self) -> io::Result<Size> {
        Ok(self.size)
    }

    fn draw<F>(&mut self, _render: F) -> io::Result<()>
    where
        F: FnOnce(&mut ratatui::Frame<'_>),
    {
        Ok(())
    }
}

impl TerminalSession for StubSession {
    fn restore(&mut self) -> io::Result<()> {
        if let Some(count) = &self.restore_count {
            count.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct RestoreProbeDriver;

impl RuntimeDriver for RestoreProbeDriver {
    type Output = ();

    fn on_iteration(
        &mut self,
        _observation: &RuntimeObservation,
        _handle: &mut RuntimeDriverHandle<'_>,
    ) -> AppResult<RuntimeDriverDecision> {
        Ok(RuntimeDriverDecision::Finish)
    }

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

struct EmptyPdfBackend {
    path: PathBuf,
}

impl EmptyPdfBackend {
    fn new() -> Self {
        Self {
            path: PathBuf::from("empty.pdf"),
        }
    }
}

impl PdfBackend for EmptyPdfBackend {
    fn path(&self) -> &Path {
        &self.path
    }

    fn doc_id(&self) -> u64 {
        0
    }

    fn page_count(&self) -> usize {
        0
    }

    fn page_dimensions(&self, _page: usize) -> AppResult<(f32, f32)> {
        Err(AppError::invalid_argument("empty pdf"))
    }

    fn render_page(&self, _page: usize, _scale: f32) -> AppResult<RgbaFrame> {
        Err(AppError::invalid_argument("empty pdf"))
    }

    fn extract_text_page(&self, _page: usize) -> AppResult<TextPage> {
        Err(AppError::invalid_argument("empty pdf"))
    }

    fn extract_outline(&self) -> AppResult<Vec<OutlineNode>> {
        Ok(Vec::new())
    }
}

fn test_pdf_backend() -> SharedPdfBackend {
    let file = unique_temp_path(".pdf");
    fs::write(&file, build_pdf(&["page"])).expect("test pdf should be created");
    let backend = HayroPdfBackend::open(&file).expect("backend should open");
    fs::remove_file(&file).expect("test pdf should be removed");
    Arc::new(backend)
}

#[test]
fn run_event_runtime_restores_session_when_pdf_has_no_pages() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let restore_count = Arc::new(AtomicUsize::new(0));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let session = StubSession::with_restore_count(80, 24, Arc::clone(&restore_count));
    let backend: SharedPdfBackend = Arc::new(EmptyPdfBackend::new());
    let driver = RestoreProbeDriver;

    let err = tokio_runtime
        .block_on(app.run_event_runtime(
            backend,
            session,
            crate::app::RuntimeMode::Headless,
            driver,
        ))
        .expect_err("empty backend should fail before the loop starts");

    assert!(err.to_string().contains("pdf has no pages"));
    assert_eq!(restore_count.load(Ordering::Relaxed), 1);
}

#[test]
fn resolve_command_scales_default_pan_step_and_leaves_explicit_amounts_unchanged() {
    let app = App::new_with_options(AppOptions::default()).expect("app init");
    let large = StubSession::new(80, 24);

    assert_eq!(
        app.resolve_command(
            &large,
            Command::Pan {
                direction: PanDirection::Right,
                amount: PanAmount::DefaultStep,
            },
        ),
        Command::Pan {
            direction: PanDirection::Right,
            amount: PanAmount::Cells(4),
        }
    );

    let small = StubSession::new(20, 5);
    assert_eq!(
        app.resolve_command(
            &small,
            Command::Pan {
                direction: PanDirection::Down,
                amount: PanAmount::DefaultStep,
            },
        ),
        Command::Pan {
            direction: PanDirection::Down,
            amount: PanAmount::Cells(1),
        }
    );

    let resolved = app.resolve_command_request(
        &large,
        CommandRequest::new(
            Command::Pan {
                direction: PanDirection::Left,
                amount: PanAmount::Cells(3),
            },
            CommandInvocationSource::CommandPaletteInput,
        ),
    );
    assert_eq!(
        resolved.command,
        Command::Pan {
            direction: PanDirection::Left,
            amount: PanAmount::Cells(3),
        }
    );
}

#[test]
fn wake_event_flushes_expired_sequence_command() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let mut registry = SequenceRegistry::new();
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('g')],
            Command::OpenHelp,
        )
        .expect("single-key binding should register");
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('g'), ShortcutKey::char('g')],
            Command::FirstPage,
        )
        .expect("multi-key binding should register");
    app.interaction =
        InteractionSubsystem::with_sequence_registry_and_timeout(registry, Duration::ZERO);

    app.interaction
        .handle_key_event(
            &mut app.state,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        )
        .expect("first key should be captured");

    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Wake),
            &mut runtime,
            &mut document,
        )
        .expect("wake should be handled");

    assert!(matches!(control, RuntimeControl::Continue));
    assert_eq!(app.state.mode, crate::app::Mode::Help);
    assert!(!matches!(
        runtime.event_rx.try_recv(),
        Ok(DomainEvent::Command(_))
    ));
}

#[test]
fn input_outcome_applies_expired_command_before_latest_command() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let mut registry = SequenceRegistry::new();
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('g')],
            Command::ZoomIn,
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
            &[ShortcutKey::char('x')],
            Command::ZoomReset,
        )
        .expect("single-key binding should register");
    app.interaction =
        InteractionSubsystem::with_sequence_registry_and_timeout(registry, Duration::ZERO);

    app.interaction
        .handle_key_event(
            &mut app.state,
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
        )
        .expect("first key should be captured");

    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Input(Event::Key(KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )))),
            &mut runtime,
            &mut document,
        )
        .expect("input should be handled");

    assert!(matches!(control, RuntimeControl::Continue));
    assert_eq!(
        app.state.zoom, 1.0,
        "expired zoom-in must run before zoom-reset"
    );
    assert!(!matches!(
        runtime.event_rx.try_recv(),
        Ok(DomainEvent::Command(_))
    ));
}

#[test]
fn focus_changing_timeout_drops_waited_input() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let mut registry = SequenceRegistry::new();
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('x')],
            Command::OpenHelp,
        )
        .expect("single-key binding should register");
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('x'), ShortcutKey::char('x')],
            Command::LastPage,
        )
        .expect("multi-key binding should register");
    registry
        .register_exact(
            ConditionExpr::Always,
            &[ShortcutKey::char('j')],
            Command::HelpScrollDown,
        )
        .expect("help binding should register");
    app.interaction =
        InteractionSubsystem::with_sequence_registry_and_timeout(registry, Duration::ZERO);

    app.interaction
        .handle_key_event(
            &mut app.state,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        )
        .expect("first key should be captured");

    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Input(Event::Key(KeyEvent::new(
                KeyCode::Char('j'),
                KeyModifiers::NONE,
            )))),
            &mut runtime,
            &mut document,
        )
        .expect("input should be handled");

    assert!(matches!(control, RuntimeControl::Continue));
    assert_eq!(app.state.mode, crate::app::Mode::Help);
    assert_eq!(app.state.help_scroll, 0);
}

#[test]
fn palette_close_from_input_applies_before_queued_input() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    app.interaction
        .palette
        .pending_requests
        .push_back(crate::app::PaletteRequest::Open {
            kind: crate::palette::PaletteKind::Command,
            options: crate::palette::PaletteOpenOptions::default(),
        });
    assert!(app.interaction.apply_palette_requests(&mut app.state));
    assert_eq!(app.state.mode, crate::app::Mode::Palette);
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime
        .event_tx
        .send(DomainEvent::Input(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        ))))
        .expect("queued input should be accepted");
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Input(Event::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            )))),
            &mut runtime,
            &mut document,
        )
        .expect("palette close input should be handled");

    assert!(matches!(control, RuntimeControl::Continue));
    assert_eq!(app.state.mode, crate::app::Mode::Normal);
    assert!(matches!(
        runtime.event_rx.try_recv(),
        Ok(DomainEvent::Input(Event::Key(key)))
            if key.code == KeyCode::Char('x')
    ));
}

#[test]
fn command_error_becomes_notice_and_runtime_continues() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Command(CommandRequest::new(
                Command::GotoPage { page: 999 },
                CommandInvocationSource::Binding,
            ))),
            &mut runtime,
            &mut document,
        )
        .expect("command error should be handled as a notice");

    assert!(matches!(control, RuntimeControl::Continue));
    let notice = app.state.notice.expect("command error should set a notice");
    assert_eq!(notice.level, crate::app::NoticeLevel::Warning);
    assert_eq!(notice.message, "page 999 is out of range (1-1)");
    assert!(runtime.event_rx.try_recv().is_err());
}

#[test]
fn reload_document_command_starts_reload_without_blocking_loop() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Command(CommandRequest::new(
                Command::ReloadDocument,
                CommandInvocationSource::CommandPaletteInput,
            ))),
            &mut runtime,
            &mut document,
        )
        .expect("reload command should be handled");

    assert!(matches!(control, RuntimeControl::Continue));
    assert!(runtime.reload_in_flight);
}

#[test]
fn document_reload_success_replaces_document_clamps_page_and_resets_retry_state() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let file = unique_temp_path("reload_success.pdf");
    fs::write(&file, build_pdf(&["one", "two", "three"]))
        .expect("first test pdf should be created");
    let first = Arc::new(HayroPdfBackend::open(&file).expect("first backend should open"))
        as SharedPdfBackend;
    let old_doc_id = first.doc_id();
    let mut document = ActiveDocument::new(Arc::clone(&first));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    app.state.current_page = 2;
    app.state
        .set_warning_notice("Could not reload changed document: invalid");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&first),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.ui_actor.clear_redraw();
    runtime.reload_in_flight = true;
    runtime.reload_retry_attempts = 3;

    fs::write(&file, build_pdf(&["new one", "new two"]))
        .expect("second test pdf should replace first");
    let second = Arc::new(HayroPdfBackend::open(&file).expect("second backend should open"))
        as SharedPdfBackend;
    assert_ne!(old_doc_id, second.doc_id());

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
            reason: DocumentReloadReason::FileChanged,
            generation: 0,
            result: Ok(second),
        })),
        &mut runtime,
        &mut document,
    )
    .expect("reload result should be handled");

    assert_ne!(document.backend.doc_id(), old_doc_id);
    assert_eq!(document.backend.page_count(), 2);
    assert_eq!(app.state.current_page, 1);
    assert_eq!(runtime.reload_retry_attempts, 0);
    assert!(app.state.notice.is_none());
    assert!(runtime.ui_actor.needs_redraw());
    fs::remove_file(&file).expect("test file should be removed");
}

#[test]
fn document_reload_replaces_backend_when_doc_id_matches() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let file = unique_temp_path("reload_same_doc_id.pdf");
    fs::write(&file, build_pdf(&["same content"])).expect("test pdf should be created");
    let first = Arc::new(HayroPdfBackend::open(&file).expect("first backend should open"))
        as SharedPdfBackend;
    let second = Arc::new(HayroPdfBackend::open(&file).expect("second backend should open"))
        as SharedPdfBackend;
    assert_eq!(first.doc_id(), second.doc_id());
    assert!(!Arc::ptr_eq(&first, &second));

    let mut document = ActiveDocument::new(Arc::clone(&first));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&first),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.ui_actor.clear_redraw();
    runtime.reload_in_flight = true;
    runtime.reload_retry_attempts = 2;

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
            reason: DocumentReloadReason::Manual,
            generation: 0,
            result: Ok(Arc::clone(&second)),
        })),
        &mut runtime,
        &mut document,
    )
    .expect("reload result should be handled");

    assert!(Arc::ptr_eq(&document.backend, &second));
    assert_eq!(runtime.reload_retry_attempts, 0);
    assert!(runtime.ui_actor.needs_redraw());
    fs::remove_file(&file).expect("test file should be removed");
}

#[test]
fn manual_document_reload_failure_keeps_previous_document() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let old_doc_id = backend.doc_id();
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.ui_actor.clear_redraw();
    runtime.reload_in_flight = true;

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
            reason: DocumentReloadReason::Manual,
            generation: 0,
            result: Err("still being written".to_string()),
        })),
        &mut runtime,
        &mut document,
    )
    .expect("reload failure should be handled");

    assert_eq!(document.backend.doc_id(), old_doc_id);
    assert!(!runtime.reload_in_flight);
    let notice = app.state.notice.expect("reload failure should set notice");
    assert_eq!(notice.level, crate::app::NoticeLevel::Error);
    assert!(notice.message.contains("still being written"));
}

#[test]
fn file_reload_failure_keeps_previous_document_and_retries_quietly() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let old_doc_id = backend.doc_id();
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.ui_actor.clear_redraw();
    runtime.reload_in_flight = true;

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
            reason: DocumentReloadReason::FileChanged,
            generation: 0,
            result: Err("still being written".to_string()),
        })),
        &mut runtime,
        &mut document,
    )
    .expect("reload failure should be handled");

    assert_eq!(document.backend.doc_id(), old_doc_id);
    assert!(!runtime.reload_in_flight);
    assert_eq!(runtime.reload_retry_attempts, 1);
    assert!(app.state.notice.is_none());

    let retry = tokio_runtime
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(1), runtime.event_rx.recv()).await
        })
        .expect("retry event should arrive")
        .expect("loop event channel should stay open");
    assert!(matches!(
        retry,
        DomainEvent::ReloadDocument(DocumentReloadRequest {
            reason: DocumentReloadReason::FileChanged,
            retry: true,
            ..
        })
    ));
}

#[test]
fn file_reload_failure_after_retry_budget_shows_warning() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let old_doc_id = backend.doc_id();
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.ui_actor.clear_redraw();
    runtime.reload_in_flight = true;
    runtime.reload_retry_attempts = 5;

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
            reason: DocumentReloadReason::FileChanged,
            generation: 0,
            result: Err("still invalid after retries".to_string()),
        })),
        &mut runtime,
        &mut document,
    )
    .expect("reload failure should be handled");

    assert_eq!(document.backend.doc_id(), old_doc_id);
    assert!(!runtime.reload_in_flight);
    assert_eq!(runtime.reload_retry_attempts, 5);
    assert!(runtime.ui_actor.needs_redraw());
    let notice = app.state.notice.expect("reload failure should set notice");
    assert_eq!(notice.level, crate::app::NoticeLevel::Warning);
    assert!(notice.message.contains("still invalid after retries"));
    assert!(runtime.event_rx.try_recv().is_err());
}

#[test]
fn completed_reload_with_pending_request_starts_pending_reload_and_discards_stale_result() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();

    for stale_succeeded in [false, true] {
        let file = unique_temp_path("reload_stale.pdf");
        fs::write(&file, build_pdf(&["one", "two", "three"]))
            .expect("first test pdf should be created");
        let first = Arc::new(HayroPdfBackend::open(&file).expect("first backend should open"))
            as SharedPdfBackend;
        let old_doc_id = first.doc_id();
        let mut document = ActiveDocument::new(Arc::clone(&first));
        let mut app = App::new_with_options(AppOptions::default()).expect("app init");
        let (event_tx, event_rx, event_bus) =
            crate::app::event_bus::EventBusRuntime::spawn_headless();
        let session = StubSession::new(80, 24);
        let mut runtime = app
            .initialize_runtime(
                Arc::clone(&first),
                session,
                crate::app::RuntimeMode::Headless,
                event_tx,
                event_rx,
                event_bus,
            )
            .expect("runtime should initialize");
        runtime.ui_actor.clear_redraw();
        runtime.reload_in_flight = true;
        runtime.reload_retry_attempts = 2;

        // Queue a fresh reload through the event boundary while the current reload is in flight.
        app.handle_waited_event(
            RuntimeEvent::Event(DomainEvent::ReloadDocument(DocumentReloadRequest::new(
                DocumentReloadReason::FileChanged,
            ))),
            &mut runtime,
            &mut document,
        )
        .expect("pending reload should be queued");

        let result = if stale_succeeded {
            fs::write(&file, build_pdf(&["stale one", "stale two"]))
                .expect("second test pdf should replace first");
            let stale = Arc::new(HayroPdfBackend::open(&file).expect("stale backend should open"))
                as SharedPdfBackend;
            assert_ne!(old_doc_id, stale.doc_id());
            Ok(stale)
        } else {
            Err("stale failure".to_string())
        };

        app.handle_waited_event(
            RuntimeEvent::Event(DomainEvent::DocumentReloaded(DocumentReloadResult {
                reason: DocumentReloadReason::FileChanged,
                generation: 0,
                result,
            })),
            &mut runtime,
            &mut document,
        )
        .expect("stale reload completion should yield to pending reload");

        assert_eq!(document.backend.doc_id(), old_doc_id);
        assert!(runtime.reload_in_flight);
        assert!(runtime.pending_reload.is_none());
        assert_eq!(runtime.reload_retry_attempts, 0);
        assert!(app.state.notice.is_none());
        assert!(!runtime.ui_actor.needs_redraw());

        runtime.event_bus.shutdown();
        fs::remove_file(&file).expect("test file should be removed");
    }
}

#[test]
fn stale_generation_reload_retry_is_ignored() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.reload_generation = 2;
    runtime.reload_retry_attempts = 3;
    runtime.ui_actor.clear_redraw();

    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::ReloadDocument(DocumentReloadRequest::retry(
            DocumentReloadReason::FileChanged,
            1,
        ))),
        &mut runtime,
        &mut document,
    )
    .expect("stale retry should be handled");

    assert!(!runtime.reload_in_flight);
    assert!(runtime.pending_reload.is_none());
    assert_eq!(runtime.reload_generation, 2);
    assert_eq!(runtime.reload_retry_attempts, 3);
    assert!(app.state.notice.is_none());
    assert!(!runtime.ui_actor.needs_redraw());
}

#[test]
fn command_event_returns_break_when_effect_channel_is_closed() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    runtime.event_rx.close();
    let mut document = ActiveDocument::new(Arc::clone(&backend));

    let control = app
        .handle_waited_event(
            RuntimeEvent::Event(DomainEvent::Command(CommandRequest::new(
                Command::NextPage,
                CommandInvocationSource::Binding,
            ))),
            &mut runtime,
            &mut document,
        )
        .expect("command should be handled");

    assert!(matches!(control, RuntimeControl::Break));
}

#[test]
fn noop_command_redraws_only_when_visible_state_changes() {
    let tokio_runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime should build");
    let _guard = tokio_runtime.enter();
    let backend = test_pdf_backend();
    let mut app = App::new_with_options(AppOptions::default()).expect("app init");
    let (event_tx, event_rx, event_bus) = crate::app::event_bus::EventBusRuntime::spawn_headless();
    let session = StubSession::new(80, 24);
    let mut runtime = app
        .initialize_runtime(
            Arc::clone(&backend),
            session,
            crate::app::RuntimeMode::Headless,
            event_tx,
            event_rx,
            event_bus,
        )
        .expect("runtime should initialize");
    let mut document = ActiveDocument::new(Arc::clone(&backend));
    runtime.ui_actor.clear_redraw();

    // Noop without notice or state change does not request a redraw.
    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::Command(CommandRequest::new(
            Command::PrevPage,
            CommandInvocationSource::Binding,
        ))),
        &mut runtime,
        &mut document,
    )
    .expect("command should be handled");
    assert!(!runtime.ui_actor.needs_redraw());
    let event = match runtime.event_rx.try_recv() {
        Ok(DomainEvent::App(event)) => event,
        other => panic!("expected command event, got {other:?}"),
    };
    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::App(event)),
        &mut runtime,
        &mut document,
    )
    .expect("app event should be handled");
    assert!(!runtime.ui_actor.needs_redraw());

    // Noop that clears a visible notice requests a redraw.
    app.state.set_warning_notice("old warning");
    runtime.ui_actor.clear_redraw();
    app.handle_waited_event(
        RuntimeEvent::Event(DomainEvent::Command(CommandRequest::new(
            Command::PrevPage,
            CommandInvocationSource::Binding,
        ))),
        &mut runtime,
        &mut document,
    )
    .expect("command should be handled");
    assert!(app.state.notice.is_none());
    assert!(runtime.ui_actor.needs_redraw());
}
