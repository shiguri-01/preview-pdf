use std::convert::Infallible;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::{Frame, Terminal};
use unicode_width::UnicodeWidthStr;

use crate::backend::SharedPdfBackend;
use crate::error::{AppError, AppResult};
use crate::event::{DocumentReloadReason, DocumentReloadRequest, DomainEvent};
use crate::input::shortcut::{ShortcutKey, format_shortcut_key, parse_shortcut_sequence};

use super::core::App;
use super::runtime_driver::{
    RuntimeDriver, RuntimeDriverDecision, RuntimeDriverHandle, RuntimeMetricsSnapshot, RuntimeMode,
    RuntimeObservation,
};
use super::state::{Mode, Notice};
use super::terminal_session::{TerminalSession, TerminalSurface};

pub const DEFAULT_HEADLESS_WIDTH: u16 = 100;
pub const DEFAULT_HEADLESS_HEIGHT: u16 = 30;
pub const DEFAULT_HEADLESS_STEP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct HeadlessTerminalShared {
    size: Size,
    last_screen: String,
}

#[derive(Debug, Clone)]
pub(crate) struct HeadlessTerminalHandle {
    shared: Arc<Mutex<HeadlessTerminalShared>>,
}

impl HeadlessTerminalHandle {
    fn size(&self) -> Size {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size
    }

    fn set_size(&self, width: u16, height: u16) {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size = Size::new(width, height);
    }

    fn screen_text(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_screen
            .clone()
    }
}

pub(crate) struct HeadlessTerminalSession {
    terminal: Terminal<TestBackend>,
    shared: Option<Arc<Mutex<HeadlessTerminalShared>>>,
}

impl HeadlessTerminalSession {
    pub(crate) fn new(width: u16, height: u16) -> io::Result<Self> {
        let terminal = infallible_to_io(Terminal::new(TestBackend::new(width, height)))?;
        Ok(Self {
            terminal,
            shared: None,
        })
    }

    pub(crate) fn with_handle(
        width: u16,
        height: u16,
    ) -> io::Result<(Self, HeadlessTerminalHandle)> {
        let terminal = infallible_to_io(Terminal::new(TestBackend::new(width, height)))?;
        let initial_screen = render_buffer_to_string(terminal.backend().buffer());
        let shared = Arc::new(Mutex::new(HeadlessTerminalShared {
            size: Size::new(width, height),
            last_screen: initial_screen,
        }));
        let handle = HeadlessTerminalHandle {
            shared: Arc::clone(&shared),
        };
        Ok((
            Self {
                terminal,
                shared: Some(shared),
            },
            handle,
        ))
    }

    pub(crate) fn restore(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn apply_resize(&mut self, target: Size) -> io::Result<()> {
        let current = infallible_to_io(self.terminal.size())?;
        if current != target {
            self.terminal
                .backend_mut()
                .resize(target.width, target.height);
            infallible_to_io(
                self.terminal
                    .resize(Rect::new(0, 0, target.width, target.height)),
            )?;
        }
        Ok(())
    }
}

impl TerminalSession for HeadlessTerminalSession {
    fn restore(&mut self) -> io::Result<()> {
        HeadlessTerminalSession::restore(self)
    }
}

impl TerminalSurface for HeadlessTerminalSession {
    fn size(&self) -> io::Result<Size> {
        match &self.shared {
            Some(shared) => Ok(shared.lock().unwrap_or_else(PoisonError::into_inner).size),
            None => infallible_to_io(self.terminal.size()),
        }
    }

    fn draw<F>(&mut self, render: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        if let Some(shared) = self.shared.as_ref() {
            let target = shared.lock().unwrap_or_else(PoisonError::into_inner).size;
            self.apply_resize(target)?;
        }
        infallible_to_io(self.terminal.draw(render))?;
        if let Some(shared) = self.shared.as_ref() {
            let screen = render_buffer_to_string(self.terminal.backend().buffer());
            shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_screen = screen;
        }
        Ok(())
    }
}

fn render_buffer_to_string(buffer: &Buffer) -> String {
    let area = buffer.area;
    let mut rows = Vec::with_capacity(usize::from(area.height));
    for y in area.top()..area.bottom() {
        let mut line = String::with_capacity(usize::from(area.width));
        let mut x = area.left();
        while x < area.right() {
            if let Some(cell) = buffer.cell((x, y)) {
                let symbol = cell.symbol();
                line.push_str(symbol);
                let width = UnicodeWidthStr::width(symbol).max(1);
                x = x.saturating_add(u16::try_from(width).unwrap_or(1));
            } else {
                x = x.saturating_add(1);
            }
        }
        rows.push(line.trim_end().to_string());
    }
    rows.join("\n")
}

/// Configuration for `App::run_headless`.
///
/// Steps settle on `system_idle` (current page cached, render/encode/search/reload work finished,
/// and no pending redraws or queued events). Asynchronous highlight geometry resolution and
/// delayed reload retries are outside that boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadlessConfig {
    pub width: u16,
    pub height: u16,
    pub step_timeout: Duration,
    pub capture_each_step: bool,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(all(test, feature = "dev-tools")), allow(dead_code))]
pub enum HeadlessStep {
    Key(KeyEvent),
    Keys(Vec<KeyEvent>),
    Resize(u16, u16),
    ReloadFile,
    Snapshot { label: String },
}

#[cfg(test)]
impl HeadlessStep {
    pub fn keys(spec: &str) -> AppResult<Self> {
        Ok(Self::Keys(parse_key_sequence(spec)?))
    }

    pub fn resize(width: u16, height: u16) -> Self {
        Self::Resize(width, height)
    }

    pub fn reload_file() -> Self {
        Self::ReloadFile
    }

    pub fn snapshot(label: impl Into<String>) -> Self {
        Self::Snapshot {
            label: label.into(),
        }
    }
}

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

#[cfg(test)]
impl HeadlessFrameSnapshot {
    pub fn status_line(&self) -> &str {
        self.screen.rsplit('\n').next().unwrap_or("")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeadlessRunReport {
    pub frames: Vec<HeadlessFrameSnapshot>,
    pub final_frame: HeadlessFrameSnapshot,
    #[cfg_attr(not(test), allow(dead_code))]
    pub exited: bool,
}

#[cfg(test)]
impl HeadlessRunReport {
    pub fn frame(&self, label: &str) -> Option<&HeadlessFrameSnapshot> {
        self.frames.iter().find(|frame| frame.label == label)
    }
}

pub fn parse_key_sequence(spec: &str) -> AppResult<Vec<KeyEvent>> {
    if spec.is_empty() {
        return Err(AppError::invalid_argument("key sequence must not be empty"));
    }

    let mut keys = Vec::new();
    let mut chars = spec.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            keys.push(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            continue;
        }
        if chars.peek().is_none() {
            keys.push(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
            continue;
        }

        let mut token = String::new();
        loop {
            let Some(next) = chars.next() else {
                return Err(AppError::invalid_argument(format!(
                    "invalid key sequence {spec:?}: unterminated angle key"
                )));
            };
            if next == '>' {
                break;
            }
            token.push(next);
        }

        keys.push(parse_angle_key_event(&token, spec)?);
    }

    Ok(keys)
}

fn parse_angle_key_event(token: &str, full_spec: &str) -> AppResult<KeyEvent> {
    if token.eq_ignore_ascii_case("lt") {
        return Ok(KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE));
    }
    if token.eq_ignore_ascii_case("comma") {
        return Ok(KeyEvent::new(KeyCode::Char(','), KeyModifiers::NONE));
    }

    let normalized = normalize_angle_token(token);
    let parsed = parse_shortcut_sequence(&format!("<{normalized}>")).map_err(|err| {
        AppError::invalid_argument(format!("invalid key sequence {full_spec:?}: {err}"))
    })?;
    let shortcut = parsed
        .into_iter()
        .next()
        .ok_or_else(|| AppError::invalid_argument("key sequence must not be empty"))?;
    Ok(KeyEvent::new(shortcut.code(), shortcut.modifiers()))
}

fn normalize_angle_token(token: &str) -> String {
    let mut parts: Vec<&str> = token.split('-').collect();
    if let Some(last) = parts.last_mut() {
        if last.eq_ignore_ascii_case("bs") {
            *last = "backspace";
        } else if last.eq_ignore_ascii_case("cr") || last.eq_ignore_ascii_case("return") {
            *last = "enter";
        }
    }
    parts.join("-")
}

impl App {
    pub async fn run_headless(
        &mut self,
        backend: SharedPdfBackend,
        config: HeadlessConfig,
        steps: Vec<HeadlessStep>,
    ) -> AppResult<HeadlessRunReport> {
        if config.width == 0 || config.height == 0 {
            return Err(AppError::invalid_argument(
                "headless terminal dimensions must be greater than zero",
            ));
        }

        self.render.presenter.initialize_headless_for_perf()?;
        let (session, terminal_handle) =
            HeadlessTerminalSession::with_handle(config.width, config.height).map_err(
                |source| AppError::io_with_context(source, "initializing headless terminal"),
            )?;
        let driver = HeadlessRuntimeDriver::new(config, steps, terminal_handle);
        self.run_event_runtime(backend, session, RuntimeMode::Headless, driver)
            .await
    }
}

struct ActiveKeyBatch {
    label: String,
    keys: Vec<KeyEvent>,
    next_index: usize,
}

struct HeadlessRuntimeDriver {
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

impl HeadlessRuntimeDriver {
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

    fn capture_snapshot(
        &self,
        label: impl Into<String>,
        observation: &RuntimeObservation,
        exited: bool,
    ) -> HeadlessFrameSnapshot {
        let size = self.terminal.size();
        HeadlessFrameSnapshot {
            label: label.into(),
            screen: self.terminal.screen_text(),
            width: size.width,
            height: size.height,
            current_page: observation.current_page,
            page_count: observation.page_count,
            mode: observation.mode,
            zoom: observation.zoom,
            notice: observation.notice.clone(),
            viewer_has_image: observation.viewer_has_image,
            palette_open: observation.palette_open,
            exited,
        }
    }
}

impl RuntimeDriver for HeadlessRuntimeDriver {
    type Output = HeadlessRunReport;

    fn on_iteration(
        &mut self,
        observation: &RuntimeObservation,
        handle: &mut RuntimeDriverHandle<'_>,
    ) -> AppResult<RuntimeDriverDecision> {
        self.last_observation = Some(observation.clone());

        // While sending a multi-key sequence (such as `3G` or `gg`), dispatch the next key as
        // soon as queued events are drained so slow background prefetch cannot trip the sequence
        // timeout between keystrokes.
        if observation.pending_key_sequence
            && observation.event_queue_empty
            && let Some(batch) = self.active_keys.as_mut()
            && let Some(key) = batch.keys.get(batch.next_index).copied()
        {
            batch.next_index += 1;
            self.step_started_at = Instant::now();
            handle.enqueue_event(DomainEvent::Input(Event::Key(key)))?;
            return Ok(RuntimeDriverDecision::Continue);
        }

        if !observation.system_idle {
            if self.step_started_at.elapsed() >= self.config.step_timeout {
                return Err(AppError::unsupported(format!(
                    "headless scenario timed out after {:?} waiting for idle (step_index={}, page={}/{}, cached={}, render_in_flight={}, presenter_pending={}, redraw_pending={}, event_queue_empty={}, reload_in_flight={}, search_in_flight={})",
                    self.config.step_timeout,
                    self.step_index,
                    observation.current_page + 1,
                    observation.page_count,
                    observation.current_cached,
                    observation.render_in_flight,
                    observation.presenter_pending,
                    observation.redraw_pending,
                    observation.event_queue_empty,
                    observation.reload_in_flight,
                    observation.search_in_flight,
                )));
            }
            return Ok(RuntimeDriverDecision::Continue);
        }

        if !self.initial_settled {
            self.initial_settled = true;
            if self.config.capture_each_step {
                self.frames
                    .push(self.capture_snapshot("initial", observation, false));
            }
        }

        if let Some(batch) = self.active_keys.as_mut() {
            if let Some(key) = batch.keys.get(batch.next_index).copied() {
                batch.next_index += 1;
                self.step_started_at = Instant::now();
                handle.enqueue_event(DomainEvent::Input(Event::Key(key)))?;
                return Ok(RuntimeDriverDecision::Continue);
            }
            if let Some(finished) = self.active_keys.take()
                && self.config.capture_each_step
            {
                self.frames
                    .push(self.capture_snapshot(finished.label, observation, false));
            }
        } else if let Some(label) = self.pending_step_label.take()
            && self.config.capture_each_step
        {
            self.frames
                .push(self.capture_snapshot(label, observation, false));
        }

        while self.step_index < self.steps.len() {
            let index = self.step_index;
            let step = self.steps[index].clone();
            self.step_index += 1;

            match step {
                HeadlessStep::Snapshot { label } => {
                    self.frames
                        .push(self.capture_snapshot(label, observation, false));
                }
                HeadlessStep::Key(key) => {
                    self.pending_step_label =
                        Some(format_step_label(index, &HeadlessStep::Key(key)));
                    self.step_started_at = Instant::now();
                    handle.enqueue_event(DomainEvent::Input(Event::Key(key)))?;
                    return Ok(RuntimeDriverDecision::Continue);
                }
                HeadlessStep::Keys(keys) => {
                    let Some(first) = keys.first().copied() else {
                        continue;
                    };
                    let label = format_step_label(index, &HeadlessStep::Keys(keys.clone()));
                    self.active_keys = Some(ActiveKeyBatch {
                        label,
                        keys,
                        next_index: 1,
                    });
                    self.step_started_at = Instant::now();
                    handle.enqueue_event(DomainEvent::Input(Event::Key(first)))?;
                    return Ok(RuntimeDriverDecision::Continue);
                }
                HeadlessStep::Resize(width, height) => {
                    if width == 0 || height == 0 {
                        return Err(AppError::invalid_argument(
                            "headless terminal dimensions must be greater than zero",
                        ));
                    }
                    self.terminal.set_size(width, height);
                    self.pending_step_label = Some(format_step_label(
                        index,
                        &HeadlessStep::Resize(width, height),
                    ));
                    self.step_started_at = Instant::now();
                    handle.enqueue_event(DomainEvent::Input(Event::Resize(width, height)))?;
                    return Ok(RuntimeDriverDecision::Continue);
                }
                HeadlessStep::ReloadFile => {
                    self.pending_step_label =
                        Some(format_step_label(index, &HeadlessStep::ReloadFile));
                    self.step_started_at = Instant::now();
                    handle.enqueue_event(DomainEvent::ReloadDocument(
                        DocumentReloadRequest::new(DocumentReloadReason::FileChanged),
                    ))?;
                    return Ok(RuntimeDriverDecision::Continue);
                }
            }
        }

        Ok(RuntimeDriverDecision::Finish)
    }

    fn on_finish(
        &mut self,
        observation: RuntimeObservation,
        _metrics: RuntimeMetricsSnapshot,
    ) -> AppResult<Self::Output> {
        let final_frame = self.capture_snapshot("final", &observation, false);
        Ok(HeadlessRunReport {
            frames: std::mem::take(&mut self.frames),
            final_frame,
            exited: false,
        })
    }

    fn on_break(&mut self) -> AppResult<Self::Output> {
        let observation = self.last_observation.clone().ok_or_else(|| {
            AppError::unsupported("headless runtime exited before producing an observation")
        })?;
        let final_frame = self.capture_snapshot("exit", &observation, true);
        if self.config.capture_each_step {
            self.frames.push(final_frame.clone());
        }
        Ok(HeadlessRunReport {
            frames: std::mem::take(&mut self.frames),
            final_frame,
            exited: true,
        })
    }
}

fn format_step_label(index: usize, step: &HeadlessStep) -> String {
    let ordinal = index + 1;
    match step {
        HeadlessStep::Key(key) => format!("step {ordinal}: {}", format_key_event(*key)),
        HeadlessStep::Keys(keys) => {
            let formatted = keys
                .iter()
                .copied()
                .map(format_key_event)
                .collect::<String>();
            format!("step {ordinal}: {formatted}")
        }
        HeadlessStep::Resize(width, height) => format!("step {ordinal}: resize {width}x{height}"),
        HeadlessStep::ReloadFile => format!("step {ordinal}: reload-file"),
        HeadlessStep::Snapshot { label } => label.clone(),
    }
}

fn format_key_event(key: KeyEvent) -> String {
    match ShortcutKey::try_new(key.code, key.modifiers) {
        Ok(shortcut) => format_shortcut_key(shortcut),
        Err(_) => format!("{:?}", key.code),
    }
}

fn infallible_to_io<T>(result: Result<T, Infallible>) -> io::Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(err) => match err {},
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::{Rect, Size};
    use ratatui::widgets::Paragraph;

    use super::{HeadlessTerminalSession, TerminalSurface, parse_key_sequence};

    #[test]
    fn parse_key_sequence_parses_chars_special_keys_and_modifiers() {
        let keys = parse_key_sequence(
            "2Ggg:/?<enter><esc><tab><bs><up><down><c-o><c-i><space><comma><lt>",
        )
        .expect("valid key sequence should parse");

        assert_eq!(
            keys,
            vec![
                KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
                KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char(','), KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Char('<'), KeyModifiers::NONE),
            ]
        );
    }

    #[test]
    fn parse_key_sequence_rejects_empty_and_unterminated_tokens() {
        assert!(parse_key_sequence("").is_err());
        assert!(parse_key_sequence("<enter").is_err());
        assert!(parse_key_sequence("<unknown-key>").is_err());
    }

    #[test]
    fn headless_terminal_session_renders_and_resizes_via_handle() {
        let (mut session, handle) = HeadlessTerminalSession::with_handle(12, 3)
            .expect("headless terminal should initialize");
        assert_eq!(
            session.size().expect("size should resolve"),
            Size::new(12, 3)
        );

        session
            .draw(|frame| {
                frame.render_widget(Paragraph::new("hello"), Rect::new(0, 0, 12, 1));
                frame.render_widget(Paragraph::new("status"), Rect::new(0, 2, 12, 1));
            })
            .expect("draw should succeed");
        assert_eq!(handle.screen_text(), "hello\n\nstatus");

        handle.set_size(8, 2);
        assert_eq!(
            session.size().expect("resized size should resolve"),
            Size::new(8, 2)
        );
        session
            .draw(|frame| {
                frame.render_widget(Paragraph::new("small"), frame.area());
            })
            .expect("draw after resize should succeed");
        assert_eq!(handle.screen_text(), "small\n");
    }
}
