use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(any(test, feature = "dev-tools"))]
use crossterm::event::KeyEvent;
use crossterm::event::{Event, KeyEventKind};
use notify_debouncer_full::notify::{EventKind, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use ratatui::layout::Rect;

#[cfg(any(test, feature = "dev-tools"))]
use crate::command::Action;
use crate::config::{AppConfig, GraphicsProtocol};
use crate::error::{AppError, AppResult};
use crate::keymap::SequenceResolver;
#[cfg(any(test, feature = "dev-tools"))]
use crate::keymap::parse_key_sequence;
#[cfg(any(test, feature = "dev-tools"))]
use crate::metrics::PerfStats;
use crate::metrics::RedrawReason;
use crate::pdf::{InputSource, PdfDocument};
use crate::render::RenderEngine;
use crate::render::pool::{EncodeComplete, RasterComplete, RenderWorkerSink};
use crate::search::{Search, SearchEvent, SearchEventSink};
use crate::terminal::{GraphicsContext, InteractiveTerminal, TerminalSurface};
#[cfg(any(test, feature = "dev-tools"))]
use crate::terminal::{HeadlessTerminal, HeadlessTerminalHandle};
use crate::ui::{ChromeModel, draw_chrome, draw_help_overlay, draw_palette_overlay, split_layout};
#[cfg(any(test, feature = "dev-tools"))]
use crate::viewer::{Mode, Notice};
use crate::viewer::{NoticeKind, NoticeLevel, Viewer, ViewerEffects};

const MAX_RELOAD_RETRIES: u32 = 4;
#[cfg(any(test, feature = "dev-tools"))]
const DEFAULT_HEADLESS_WIDTH: u16 = 100;
#[cfg(any(test, feature = "dev-tools"))]
const DEFAULT_HEADLESS_HEIGHT: u16 = 30;
#[cfg(any(test, feature = "dev-tools"))]
const DEFAULT_HEADLESS_STEP_TIMEOUT: Duration = Duration::from_secs(5);

pub enum RuntimeEvent {
    Input(Event),
    InputError(String),
    #[cfg(any(test, feature = "dev-tools"))]
    Action(Action),
    FileWatchChanged,
    FileWatchError(String),
    DocumentReloaded {
        request_id: u64,
        manual: bool,
        result: AppResult<Arc<PdfDocument>>,
    },
    RasterComplete(RasterComplete),
    EncodeComplete(EncodeComplete),
    Search(SearchEvent),
    LinkLabelReady,
    UrlOpenFailed,
}

#[derive(Clone)]
struct RuntimeSink {
    tx: UnboundedSender<RuntimeEvent>,
}

impl RenderWorkerSink for RuntimeSink {
    fn on_raster_complete(&self, event: RasterComplete) {
        let _ = self.tx.send(RuntimeEvent::RasterComplete(event));
    }

    fn on_encode_complete(&self, event: EncodeComplete) {
        let _ = self.tx.send(RuntimeEvent::EncodeComplete(event));
    }
}

impl SearchEventSink for RuntimeSink {
    fn send(&self, event: SearchEvent) {
        let _ = self.tx.send(RuntimeEvent::Search(event));
    }
}

#[cfg(any(test, feature = "dev-tools"))]
pub struct RuntimeObservation {
    pub page_count: usize,
    pub current_page: usize,
    pub mode: Mode,
    pub zoom: f32,
    pub notice: Option<Notice>,
    pub viewer_has_image: bool,
    pub palette_open: bool,
    pub pending_key_sequence: bool,
    pub event_queue_empty: bool,
    pub system_idle: bool,
}

#[cfg(not(any(test, feature = "dev-tools")))]
pub struct RuntimeObservation;

pub enum DriverDecision {
    Continue,
    #[cfg(any(test, feature = "dev-tools"))]
    ContinueUntil(Instant),
    #[cfg(any(test, feature = "dev-tools"))]
    Finish,
}

pub trait RuntimeDriver {
    type Output;

    fn on_iteration(
        &mut self,
        observation: &RuntimeObservation,
        tx: &UnboundedSender<RuntimeEvent>,
    ) -> AppResult<DriverDecision>;

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_finish(
        &mut self,
        observation: RuntimeObservation,
        perf: PerfStats,
    ) -> AppResult<Self::Output>;

    fn on_break(&mut self) -> AppResult<Self::Output>;
}

struct InteractiveDriver;

impl RuntimeDriver for InteractiveDriver {
    type Output = ();

    fn on_iteration(
        &mut self,
        _observation: &RuntimeObservation,
        _tx: &UnboundedSender<RuntimeEvent>,
    ) -> AppResult<DriverDecision> {
        Ok(DriverDecision::Continue)
    }

    #[cfg(any(test, feature = "dev-tools"))]
    fn on_finish(&mut self, _observation: RuntimeObservation, _perf: PerfStats) -> AppResult<()> {
        Ok(())
    }

    fn on_break(&mut self) -> AppResult<()> {
        Ok(())
    }
}

pub(crate) fn block_on_current_thread<T, F>(future: F) -> AppResult<T>
where
    F: std::future::Future<Output = AppResult<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|source| AppError::io_with_context(source, "initializing async runtime"))?;
    rt.block_on(future)
}

fn enter_interactive_session(
    requested_protocol: Option<GraphicsProtocol>,
) -> AppResult<(InteractiveTerminal, GraphicsContext)> {
    let terminal = InteractiveTerminal::enter().map_err(|source| {
        AppError::io_with_context(source, "entering interactive terminal session")
    })?;
    let graphics = GraphicsContext::probe_interactive(requested_protocol);
    Ok((terminal, graphics))
}

pub fn run_interactive(input: &InputSource, config: AppConfig) -> AppResult<()> {
    let (doc, terminal, graphics) = match input {
        InputSource::File(pdf_path) => {
            let open_path = pdf_path.to_path_buf();
            let doc_handle = std::thread::Builder::new()
                .name("pvf-open".to_string())
                .spawn(move || PdfDocument::open(&open_path).map(Arc::new))
                .ok();

            let (terminal, graphics) = enter_interactive_session(config.graphics_protocol)?;

            let doc = match doc_handle {
                Some(handle) => handle
                    .join()
                    .map_err(|_| AppError::unsupported("PDF loader thread panicked"))??,
                None => Arc::new(PdfDocument::open(pdf_path)?),
            };
            (doc, terminal, graphics)
        }
        InputSource::Stdin => {
            let doc = Arc::new(PdfDocument::open_stdin()?);
            let (terminal, graphics) = enter_interactive_session(config.graphics_protocol)?;
            (doc, terminal, graphics)
        }
    };

    block_on_current_thread(run_with_surface(
        doc,
        config,
        terminal,
        graphics,
        true,
        false,
        InteractiveDriver,
    ))
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadlessConfig {
    pub width: u16,
    pub height: u16,
    pub step_timeout: Duration,
    pub capture_each_step: bool,
}

#[cfg(any(test, feature = "dev-tools"))]
impl Default for HeadlessConfig {
    fn default() -> Self {
        Self {
            width: DEFAULT_HEADLESS_WIDTH,
            height: DEFAULT_HEADLESS_HEIGHT,
            step_timeout: DEFAULT_HEADLESS_STEP_TIMEOUT,
            capture_each_step: false,
        }
    }
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadlessStep {
    Key(KeyEvent),
    Keys(Vec<KeyEvent>),
    #[cfg(test)]
    Resize(u16, u16),
    #[cfg(test)]
    ReloadFile,
    #[cfg(test)]
    Snapshot {
        label: String,
    },
}

#[cfg(any(test, feature = "dev-tools"))]
impl HeadlessStep {
    pub fn keys(spec: &str) -> AppResult<Self> {
        let shortcuts = parse_key_sequence(spec)?;
        let events: Vec<KeyEvent> = shortcuts
            .into_iter()
            .map(|s| KeyEvent::new(s.code(), s.modifiers()))
            .collect();
        if events.len() == 1 {
            Ok(Self::Key(events[0]))
        } else {
            Ok(Self::Keys(events))
        }
    }

    #[cfg(test)]
    pub fn resize(width: u16, height: u16) -> Self {
        Self::Resize(width, height)
    }

    #[cfg(test)]
    pub fn reload_file() -> Self {
        Self::ReloadFile
    }

    #[cfg(test)]
    pub fn snapshot(label: impl Into<String>) -> Self {
        Self::Snapshot {
            label: label.into(),
        }
    }
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessFrameSnapshot {
    pub label: String,
    pub screen: String,
    pub width: u16,
    pub height: u16,
    pub current_page: usize,
    pub page_count: usize,
    pub mode: Mode,
    pub zoom: f32,
    pub notice: Option<Notice>,
    pub viewer_has_image: bool,
    pub palette_open: bool,
    pub exited: bool,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessRunReport {
    pub frames: Vec<HeadlessFrameSnapshot>,
    pub final_frame: HeadlessFrameSnapshot,
    pub exited: bool,
}

#[cfg(any(test, feature = "dev-tools"))]
pub async fn run_headless(
    doc: Arc<PdfDocument>,
    config: AppConfig,
    headless: HeadlessConfig,
    steps: Vec<HeadlessStep>,
) -> AppResult<HeadlessRunReport> {
    if headless.width == 0 || headless.height == 0 {
        return Err(AppError::invalid_argument(
            "headless terminal dimensions must be greater than zero",
        ));
    }
    let (terminal, handle) = HeadlessTerminal::new(headless.width, headless.height)
        .map_err(|source| AppError::io_with_context(source, "initializing headless terminal"))?;
    let graphics = GraphicsContext::headless_halfblocks();
    let driver = HeadlessDriver::new(headless, steps, handle);
    run_with_surface(doc, config, terminal, graphics, false, false, driver).await
}

#[cfg(any(test, feature = "dev-tools"))]
pub async fn run_driver<D: RuntimeDriver>(
    doc: Arc<PdfDocument>,
    config: AppConfig,
    terminal: HeadlessTerminal,
    graphics: GraphicsContext,
    collect_metrics: bool,
    driver: D,
) -> AppResult<D::Output> {
    run_with_surface(
        doc,
        config,
        terminal,
        graphics,
        false,
        collect_metrics,
        driver,
    )
    .await
}

struct ReloadState {
    in_flight: Option<u64>,
    pending: Option<bool>,
    retry_deadline: Option<Instant>,
    retry_attempt: u32,
    next_id: u64,
}

impl ReloadState {
    fn new() -> Self {
        Self {
            in_flight: None,
            pending: None,
            retry_deadline: None,
            retry_attempt: 0,
            next_id: 0,
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    fn is_busy(&self) -> bool {
        self.in_flight.is_some() || self.pending.is_some() || self.retry_deadline.is_some()
    }

    fn request(&mut self, manual: bool, path: &Path, tx: &UnboundedSender<RuntimeEvent>) {
        self.retry_deadline = None;
        self.retry_attempt = 0;
        if self.in_flight.is_some() {
            self.pending = Some(self.pending.unwrap_or(false) || manual);
            return;
        }
        self.start(manual, path, tx);
    }

    fn on_success(&mut self) {
        self.retry_deadline = None;
        self.retry_attempt = 0;
    }

    fn schedule_retry(&mut self, now: Instant) -> bool {
        if self.retry_attempt >= MAX_RELOAD_RETRIES {
            self.retry_attempt = 0;
            self.retry_deadline = None;
            return false;
        }
        self.retry_attempt += 1;
        let delay = Duration::from_millis(100 * u64::from(1u32 << (self.retry_attempt - 1)));
        self.retry_deadline = Some(now + delay);
        true
    }

    fn take_due_retry(&mut self, now: Instant) -> bool {
        if self.retry_deadline.is_some_and(|retry_at| now >= retry_at) {
            self.retry_deadline = None;
            return true;
        }
        false
    }

    fn start(&mut self, manual: bool, path: &Path, tx: &UnboundedSender<RuntimeEvent>) {
        self.next_id += 1;
        let request_id = self.next_id;
        self.in_flight = Some(request_id);
        let path = path.to_path_buf();
        let tx = tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = PdfDocument::open(&path).map(Arc::new);
            let _ = tx.send(RuntimeEvent::DocumentReloaded {
                request_id,
                manual,
                result,
            });
        });
    }
}

async fn run_with_surface<S: TerminalSurface, D: RuntimeDriver>(
    doc: Arc<PdfDocument>,
    config: AppConfig,
    mut surface: S,
    graphics: GraphicsContext,
    interactive_io: bool,
    collect_metrics: bool,
    mut driver: D,
) -> AppResult<D::Output> {
    let (tx, mut rx) = unbounded_channel::<RuntimeEvent>();
    let sink = Arc::new(RuntimeSink { tx: tx.clone() });

    let search = Search::new(sink.clone());
    let mut viewer = Viewer::new(Arc::clone(&doc), &config, search);
    let mut resolver = SequenceResolver::new(config.keymap.clone(), config.sequence_timeout);
    let mut render = RenderEngine::new(config.worker_threads, graphics, sink, &viewer);
    if collect_metrics {
        render.perf.enable_sample_collection();
    }

    let _input_task = interactive_io.then(|| spawn_input_task(tx.clone()));
    let _watcher = if interactive_io
        && config.watch_enabled
        && let Some(path) = doc.path()
    {
        Some(start_file_watch(
            path.to_path_buf(),
            config.watch_settle_delay,
            tx.clone(),
        )?)
    } else {
        None
    };

    let mut reload = ReloadState::new();
    let label_worker = Arc::new(tokio::sync::Semaphore::new(1));
    let apply_effects = |effects: ViewerEffects,
                         viewer: &mut Viewer,
                         render: &mut RenderEngine,
                         area: Rect,
                         dirty: &mut bool,
                         reload: &mut ReloadState,
                         reason: RedrawReason| {
        use crate::viewer::LinkEffect;
        match effects.link {
            Some(LinkEffect::Show(trigger)) => {
                let scene = render.current_scene(viewer, area);
                viewer.show_hints(&scene.slots, trigger);
            }
            Some(LinkEffect::ReadLabel { page, rect, label }) => {
                let tx = tx.clone();
                let doc = viewer.doc.clone();
                let worker = label_worker.clone();
                viewer.pending_labels += 1;
                tokio::spawn(async move {
                    let _permit = worker.acquire().await;
                    if Arc::strong_count(&label) > 1 {
                        let text =
                            tokio::task::spawn_blocking(move || doc.link_text(page.get(), rect))
                                .await
                                .unwrap_or_default();
                        let _ = label.set(text);
                    }
                    let _ = tx.send(RuntimeEvent::LinkLabelReady);
                });
            }
            Some(LinkEffect::Open(url)) if interactive_io => {
                launch_url(tx.clone(), move || open::that_detached(url));
            }
            _ => {}
        }
        if effects.redraw {
            *dirty = true;
            render.perf.record_redraw(reason);
        }
        if effects.reload_document
            && let Some(path) = viewer.doc.path()
        {
            reload.request(true, path, &tx);
        }
        effects.quit
    };
    let mut dirty = true;
    let mut last_input_at: Option<Instant> = None;

    let output = loop {
        let term_size = surface
            .size()
            .map_err(|source| AppError::io_with_context(source, "reading terminal size"))?;
        let mut layout = split_layout(Rect::new(0, 0, term_size.width, term_size.height));
        let interactive_window =
            last_input_at.is_some_and(|at| at.elapsed() < config.prefetch_pause_after_input);

        let prepared = render.prepare_and_dispatch(&viewer, layout.viewer, interactive_window);
        if viewer.reconcile_render(
            prepared.scene.effective_pan,
            prepared.all_ready,
            prepared
                .failure
                .as_ref()
                .map(|f| (f.epoch, f.page, f.message.as_str())),
        ) {
            dirty = true;
        }
        if viewer.sync_overlay(resolver.keymap()) {
            dirty = true;
        }

        if dirty {
            let palette_view = viewer.palette_view();
            let help_scroll = viewer.help_scroll();
            let occluded = palette_view.is_some() || help_scroll.is_some();
            let presentation = prepared.scene.presentation;
            let visible_pages = prepared.scene.visible_pages;
            let file_name = viewer.doc.file_name();
            let page_count = viewer.doc.page_count();
            let right_seg = viewer.status_right_segment(&resolver);
            let doc_epoch = viewer.doc.epoch();
            let mut clamped_help_max = None;

            surface
                .draw(|frame| {
                    let frame_layout = split_layout(frame.area());
                    let chrome = ChromeModel {
                        visible_pages,
                        presentation,
                        zoom: viewer.viewport.zoom(),
                        notice: viewer.notice.as_ref(),
                        file_name,
                        page_count,
                        right_segment: right_seg.as_deref(),
                    };
                    draw_chrome(frame, frame_layout, &chrome);
                    render.draw_scene(frame, frame_layout.viewer, doc_epoch, &prepared, occluded);
                    if let Some(view) = &palette_view {
                        draw_palette_overlay(frame, frame_layout.viewer, view);
                    }
                    if let Some(scroll) = help_scroll {
                        clamped_help_max = Some(draw_help_overlay(
                            frame,
                            frame_layout.viewer,
                            scroll,
                            resolver.keymap(),
                        ));
                    }
                })
                .map_err(|source| AppError::io_with_context(source, "drawing terminal frame"))?;

            if let Some(max_scroll) = clamped_help_max {
                viewer.clamp_help_scroll(max_scroll);
            }
            if render.has_ever_drawn_image {
                viewer.ensure_search_prewarmed();
            }
            dirty = false;
        }

        #[cfg(any(test, feature = "dev-tools"))]
        let obs = RuntimeObservation {
            page_count: viewer.doc.page_count(),
            current_page: viewer.viewport.page().get(),
            mode: viewer.mode(),
            zoom: viewer.viewport.zoom(),
            notice: viewer.notice.clone(),
            viewer_has_image: render.has_ever_drawn_image,
            palette_open: viewer.palette_open(),
            pending_key_sequence: resolver.has_pending(),
            event_queue_empty: rx.is_empty(),
            system_idle: (prepared.all_ready || prepared.any_failed)
                && !render.is_busy()
                && !dirty
                && rx.is_empty()
                && !reload.is_busy()
                && viewer.pending_labels == 0
                && !viewer.search_state().is_in_progress(),
        };
        #[cfg(not(any(test, feature = "dev-tools")))]
        let obs = RuntimeObservation;

        // Compute earliest conditional timer; when completely idle, `next_deadline` is None (0 Hz).
        let mut next_deadline: Option<Instant> = match driver.on_iteration(&obs, &tx)? {
            DriverDecision::Continue => None,
            #[cfg(any(test, feature = "dev-tools"))]
            DriverDecision::ContinueUntil(deadline) => Some(deadline),
            #[cfg(any(test, feature = "dev-tools"))]
            DriverDecision::Finish => break driver.on_finish(obs, render.perf.clone())?,
        };
        if let Some(d) = resolver.deadline() {
            next_deadline = Some(next_deadline.map_or(d, |cur| cur.min(d)));
        }
        if render.has_prefetch_pending()
            && interactive_window
            && let Some(at) = last_input_at
        {
            let d = at + config.prefetch_pause_after_input;
            next_deadline = Some(next_deadline.map_or(d, |cur| cur.min(d)));
        }
        if let Some(d) = reload.retry_deadline {
            next_deadline = Some(next_deadline.map_or(d, |cur| cur.min(d)));
        }

        let first_event = tokio::select! {
            maybe_ev = rx.recv() => maybe_ev,
            _ = async {
                if let Some(deadline) = next_deadline {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                }
            }, if next_deadline.is_some() => None,
        };

        // Drain incoming event(s) in batch before flushing expired timers so arriving input wins races.
        let mut should_break = false;
        let mut batch = Vec::new();
        if let Some(ev) = first_event {
            batch.push(ev);
        }
        while batch.len() < 64 {
            match rx.try_recv() {
                Ok(ev) => batch.push(ev),
                Err(_) => break,
            }
        }

        for ev in batch {
            match ev {
                RuntimeEvent::Input(term_ev) => match term_ev {
                    Event::Key(key)
                        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                    {
                        last_input_at = Some(Instant::now());
                        let pending = resolver.has_pending();
                        let resolution = resolver.handle_key(key, &viewer.key_context());
                        let mut effects =
                            viewer.handle_resolution(resolution, &mut resolver, layout.viewer);
                        effects.redraw |= pending;
                        if apply_effects(
                            effects,
                            &mut viewer,
                            &mut render,
                            layout.viewer,
                            &mut dirty,
                            &mut reload,
                            RedrawReason::Input,
                        ) {
                            should_break = true;
                            break;
                        }
                    }
                    Event::Resize(w, h) => {
                        viewer.cancel_hints();
                        layout = split_layout(Rect::new(0, 0, w, h));
                        last_input_at = Some(Instant::now());
                        dirty = true;
                        render.perf.record_redraw(RedrawReason::Input);
                    }
                    _ => {}
                },
                RuntimeEvent::UrlOpenFailed => {
                    viewer.set_notice(
                        NoticeKind::CommandFeedback,
                        NoticeLevel::Warning,
                        "cannot open URL",
                    );
                    dirty = true;
                    render.perf.record_redraw(RedrawReason::AppEvent);
                }
                RuntimeEvent::InputError(msg) => {
                    viewer.set_notice(NoticeKind::CommandFeedback, NoticeLevel::Error, msg);
                    dirty = true;
                    render.perf.record_redraw(RedrawReason::InputError);
                }
                #[cfg(any(test, feature = "dev-tools"))]
                RuntimeEvent::Action(action) => {
                    let effects = viewer.apply(
                        action,
                        crate::viewer::CommandContext {
                            keymap: resolver.keymap(),
                            viewer_area: layout.viewer,
                            trigger: None,
                        },
                    );
                    resolver.reconcile(&viewer.key_context());
                    if apply_effects(
                        effects,
                        &mut viewer,
                        &mut render,
                        layout.viewer,
                        &mut dirty,
                        &mut reload,
                        RedrawReason::Command,
                    ) {
                        should_break = true;
                        break;
                    }
                }
                RuntimeEvent::FileWatchChanged => {
                    if let Some(path) = viewer.doc.path() {
                        reload.request(false, path, &tx);
                    }
                }
                RuntimeEvent::FileWatchError(msg) => {
                    viewer.set_notice(NoticeKind::ReloadError, NoticeLevel::Warning, msg);
                    dirty = true;
                    render.perf.record_redraw(RedrawReason::AppEvent);
                }
                RuntimeEvent::DocumentReloaded {
                    request_id,
                    manual,
                    result,
                } => {
                    if reload.in_flight != Some(request_id) {
                        continue;
                    }
                    reload.in_flight = None;
                    if let Some(pending_manual) = reload.pending.take()
                        && let Some(path) = viewer.doc.path()
                    {
                        reload.start(pending_manual, path, &tx);
                        continue;
                    }
                    match result {
                        Ok(new_doc) => {
                            reload.on_success();
                            let old_epoch = viewer.doc.epoch();
                            viewer.clear_reload_notices();
                            viewer.on_document_reloaded(new_doc, resolver.keymap());
                            render.on_document_reloaded(old_epoch, &viewer);
                            dirty = true;
                            render.perf.record_redraw(RedrawReason::StateChanged);
                        }
                        Err(err) => {
                            if !manual && reload.schedule_retry(Instant::now()) {
                                continue;
                            }
                            viewer.set_notice(
                                NoticeKind::ReloadError,
                                NoticeLevel::Error,
                                format!("Could not reload document: {err}"),
                            );
                            dirty = true;
                            render.perf.record_redraw(RedrawReason::StateChanged);
                        }
                    }
                }
                RuntimeEvent::RasterComplete(res) => {
                    let visible = viewer.viewport.visible_pages(viewer.doc.page_count());
                    if render.on_raster_complete(res, viewer.doc.epoch(), visible) {
                        dirty = true;
                        render.perf.record_redraw(RedrawReason::RenderComplete);
                    }
                }
                RuntimeEvent::EncodeComplete(res) => {
                    let visible = viewer.viewport.visible_pages(viewer.doc.page_count());
                    if render.on_encode_complete(res, viewer.doc.epoch(), visible) {
                        dirty = true;
                        render.perf.record_redraw(RedrawReason::RenderComplete);
                    }
                }
                RuntimeEvent::LinkLabelReady => {
                    viewer.pending_labels -= 1;
                    viewer.palette_data_revision += 1;
                    dirty = true;
                }
                RuntimeEvent::Search(sev) => {
                    if viewer.handle_search_event(sev, resolver.keymap()) {
                        dirty = true;
                        render.perf.record_redraw(RedrawReason::AppEvent);
                    }
                }
            }
        }

        if should_break {
            break driver.on_break()?;
        }

        if let Some(resolution) = resolver.flush_timeout(&viewer.key_context()) {
            let mut effects = viewer.handle_resolution(resolution, &mut resolver, layout.viewer);
            effects.redraw = true;
            if apply_effects(
                effects,
                &mut viewer,
                &mut render,
                layout.viewer,
                &mut dirty,
                &mut reload,
                RedrawReason::Timer,
            ) {
                break driver.on_break()?;
            }
        }
        if reload.take_due_retry(Instant::now())
            && let Some(path) = viewer.doc.path()
        {
            reload.start(false, path, &tx);
        }
    };

    if let Some(handle) = _input_task {
        handle.abort();
    }
    Ok(output)
}

fn launch_url(
    tx: UnboundedSender<RuntimeEvent>,
    open: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) {
    tokio::task::spawn_blocking(move || {
        if open().is_err() {
            let _ = tx.send(RuntimeEvent::UrlOpenFailed);
        }
    });
}

fn spawn_input_task(tx: UnboundedSender<RuntimeEvent>) -> tokio::task::JoinHandle<()> {
    use futures_util::StreamExt;
    tokio::spawn(async move {
        let mut stream = crossterm::event::EventStream::new();
        while let Some(item) = stream.next().await {
            let ev = match item {
                Ok(e) => RuntimeEvent::Input(e),
                Err(e) => RuntimeEvent::InputError(e.to_string()),
            };
            if tx.send(ev).is_err() {
                return;
            }
        }
    })
}

fn start_file_watch(
    path: PathBuf,
    settle_delay: Duration,
    tx: UnboundedSender<RuntimeEvent>,
) -> AppResult<Debouncer<RecommendedWatcher, RecommendedCache>> {
    let path = path.canonicalize().map_err(|source| {
        AppError::io_with_context(source, "resolving PDF path for file watching")
    })?;
    let parent = path
        .parent()
        .expect("canonical PDF path has a parent")
        .to_path_buf();
    let mut watcher =
        new_debouncer(
            settle_delay,
            None,
            move |result: DebounceEventResult| match result {
                Ok(events) => {
                    let changed = events.iter().any(|event| {
                        event.need_rescan()
                            || (matches!(
                                event.kind,
                                EventKind::Any
                                    | EventKind::Create(_)
                                    | EventKind::Modify(_)
                                    | EventKind::Remove(_)
                            ) && event.paths.iter().any(|p| p == &path))
                    });
                    if changed {
                        let _ = tx.send(RuntimeEvent::FileWatchChanged);
                    }
                }
                Err(errors) => {
                    let msg = errors
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ");
                    let _ = tx.send(RuntimeEvent::FileWatchError(msg));
                }
            },
        )
        .map_err(|source| {
            AppError::io_with_context(std::io::Error::other(source), "starting PDF file watcher")
        })?;

    watcher
        .watch(&parent, RecursiveMode::NonRecursive)
        .map_err(|source| {
            AppError::io_with_context(std::io::Error::other(source), "watching PDF directory")
        })?;
    Ok(watcher)
}

// --- Headless driver ---

#[cfg(any(test, feature = "dev-tools"))]
struct ActiveKeyBatch {
    label: String,
    keys: Vec<KeyEvent>,
    next_index: usize,
}

#[cfg(any(test, feature = "dev-tools"))]
struct HeadlessDriver {
    config: HeadlessConfig,
    steps: Vec<HeadlessStep>,
    step_index: usize,
    initial_settled: bool,
    pending_step_label: Option<String>,
    active_keys: Option<ActiveKeyBatch>,
    step_started_at: Instant,
    terminal: HeadlessTerminalHandle,
    frames: Vec<HeadlessFrameSnapshot>,
    last_observation: Option<RuntimeObservation>,
}

#[cfg(any(test, feature = "dev-tools"))]
impl HeadlessDriver {
    fn new(
        config: HeadlessConfig,
        steps: Vec<HeadlessStep>,
        terminal: HeadlessTerminalHandle,
    ) -> Self {
        Self {
            config,
            steps,
            step_index: 0,
            initial_settled: false,
            pending_step_label: None,
            active_keys: None,
            step_started_at: Instant::now(),
            terminal,
            frames: Vec::new(),
            last_observation: None,
        }
    }

    fn capture(
        &self,
        label: impl Into<String>,
        obs: &RuntimeObservation,
        exited: bool,
    ) -> HeadlessFrameSnapshot {
        let size = self.terminal.size();
        HeadlessFrameSnapshot {
            label: label.into(),
            screen: self.terminal.screen_text(),
            width: size.width,
            height: size.height,
            current_page: obs.current_page,
            page_count: obs.page_count,
            mode: obs.mode,
            zoom: obs.zoom,
            notice: obs.notice.clone(),
            viewer_has_image: obs.viewer_has_image,
            palette_open: obs.palette_open,
            exited,
        }
    }
}

#[cfg(any(test, feature = "dev-tools"))]
impl RuntimeDriver for HeadlessDriver {
    type Output = HeadlessRunReport;

    fn on_iteration(
        &mut self,
        obs: &RuntimeObservation,
        tx: &UnboundedSender<RuntimeEvent>,
    ) -> AppResult<DriverDecision> {
        self.last_observation = Some(RuntimeObservation {
            page_count: obs.page_count,
            current_page: obs.current_page,
            mode: obs.mode,
            zoom: obs.zoom,
            notice: obs.notice.clone(),
            viewer_has_image: obs.viewer_has_image,
            palette_open: obs.palette_open,
            pending_key_sequence: obs.pending_key_sequence,
            event_queue_empty: obs.event_queue_empty,
            system_idle: obs.system_idle,
        });

        if obs.pending_key_sequence
            && obs.event_queue_empty
            && let Some(batch) = self.active_keys.as_mut()
            && let Some(key) = batch.keys.get(batch.next_index).copied()
        {
            batch.next_index += 1;
            self.step_started_at = Instant::now();
            tx.send(RuntimeEvent::Input(Event::Key(key)))
                .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
            return Ok(DriverDecision::Continue);
        }

        if !obs.system_idle {
            if self.step_started_at.elapsed() >= self.config.step_timeout {
                return Err(AppError::unsupported(format!(
                    "headless scenario timed out after {:?} waiting for idle",
                    self.config.step_timeout
                )));
            }
            return Ok(DriverDecision::ContinueUntil(
                self.step_started_at + self.config.step_timeout,
            ));
        }

        if let Some(batch) = self.active_keys.as_mut() {
            if let Some(key) = batch.keys.get(batch.next_index).copied() {
                batch.next_index += 1;
                self.step_started_at = Instant::now();
                tx.send(RuntimeEvent::Input(Event::Key(key)))
                    .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                return Ok(DriverDecision::Continue);
            }
            let finished = self.active_keys.take().expect("active batch checked");
            if self.config.capture_each_step {
                self.frames.push(self.capture(finished.label, obs, false));
            }
        } else if let Some(label) = self.pending_step_label.take()
            && self.config.capture_each_step
        {
            self.frames.push(self.capture(label, obs, false));
        }

        if !self.initial_settled {
            self.initial_settled = true;
            if self.config.capture_each_step {
                self.frames.push(self.capture("initial", obs, false));
            }
        }

        while let Some(step) = self.steps.get(self.step_index).cloned() {
            let idx = self.step_index;
            self.step_index += 1;
            match step {
                #[cfg(test)]
                HeadlessStep::Snapshot { label } => {
                    self.frames.push(self.capture(label, obs, false));
                }
                HeadlessStep::Key(key) => {
                    self.pending_step_label = Some(format!("step-{idx}"));
                    self.step_started_at = Instant::now();
                    tx.send(RuntimeEvent::Input(Event::Key(key)))
                        .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                    return Ok(DriverDecision::Continue);
                }
                HeadlessStep::Keys(keys) => {
                    if keys.is_empty() {
                        continue;
                    }
                    let first = keys[0];
                    self.active_keys = Some(ActiveKeyBatch {
                        label: format!("step-{idx}"),
                        keys,
                        next_index: 1,
                    });
                    self.step_started_at = Instant::now();
                    tx.send(RuntimeEvent::Input(Event::Key(first)))
                        .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                    return Ok(DriverDecision::Continue);
                }
                #[cfg(test)]
                HeadlessStep::Resize(w, h) => {
                    self.terminal.set_size(w, h);
                    self.pending_step_label = Some(format!("resize-{w}x{h}"));
                    self.step_started_at = Instant::now();
                    tx.send(RuntimeEvent::Input(Event::Resize(w, h)))
                        .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                    return Ok(DriverDecision::Continue);
                }
                #[cfg(test)]
                HeadlessStep::ReloadFile => {
                    self.pending_step_label = Some(format!("reload-{idx}"));
                    self.step_started_at = Instant::now();
                    tx.send(RuntimeEvent::FileWatchChanged)
                        .map_err(|_| AppError::unsupported("runtime event channel closed"))?;
                    return Ok(DriverDecision::Continue);
                }
            }
        }

        Ok(DriverDecision::Finish)
    }

    fn on_finish(&mut self, obs: RuntimeObservation, _perf: PerfStats) -> AppResult<Self::Output> {
        let final_frame = self.capture("final", &obs, false);
        Ok(HeadlessRunReport {
            frames: std::mem::take(&mut self.frames),
            final_frame,
            exited: false,
        })
    }

    fn on_break(&mut self) -> AppResult<Self::Output> {
        let obs = self.last_observation.take().unwrap_or(RuntimeObservation {
            page_count: 1,
            current_page: 0,
            mode: Mode::Normal,
            zoom: 1.0,
            notice: None,
            viewer_has_image: false,
            palette_open: false,
            pending_key_sequence: false,
            event_queue_empty: true,
            system_idle: true,
        });
        let final_frame = self.capture("final", &obs, true);
        Ok(HeadlessRunReport {
            frames: std::mem::take(&mut self.frames),
            final_frame,
            exited: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{MAX_RELOAD_RETRIES, ReloadState};

    #[tokio::test(flavor = "current_thread")]
    async fn url_launch_runs_off_the_event_loop_and_reports_failure() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (worker, thread_id) = tokio::sync::oneshot::channel();
        super::launch_url(tx, move || {
            worker
                .send(std::thread::current().id())
                .expect("record launcher thread");
            Err(std::io::Error::other("no browser"))
        });
        assert_ne!(
            thread_id.await.expect("launcher ran"),
            std::thread::current().id()
        );
        assert!(matches!(
            rx.recv().await,
            Some(super::RuntimeEvent::UrlOpenFailed)
        ));
    }

    #[test]
    fn reload_state_caps_retries_at_max_and_resets_after_exhaustion_or_success() {
        let mut reload = ReloadState::new();
        let base = Instant::now();

        for (idx, expected_ms) in [100_u64, 200, 400, 800].into_iter().enumerate() {
            assert!(
                reload.schedule_retry(base),
                "retry {} should be scheduled",
                idx + 1
            );
            let deadline = reload.retry_deadline.expect("deadline set");
            assert_eq!(deadline - base, Duration::from_millis(expected_ms));
            assert!(!reload.take_due_retry(base));
            assert!(reload.take_due_retry(deadline));
            assert!(reload.retry_deadline.is_none());
            assert_eq!(reload.retry_attempt, (idx + 1) as u32);
        }

        // Next failure after MAX_RELOAD_RETRIES stops retrying and resets state.
        assert_eq!(MAX_RELOAD_RETRIES, 4);
        assert!(!reload.schedule_retry(base));
        assert!(reload.retry_deadline.is_none());
        assert_eq!(reload.retry_attempt, 0);

        // Success clears any active retry attempt count and deadline.
        assert!(reload.schedule_retry(base));
        reload.on_success();
        assert!(reload.retry_deadline.is_none());
        assert_eq!(reload.retry_attempt, 0);
    }
}
