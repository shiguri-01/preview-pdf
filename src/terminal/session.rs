use std::io::{self, Stdout};
#[cfg(any(test, feature = "dev-tools"))]
use std::sync::{Arc, Mutex, PoisonError};

use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
#[cfg(any(test, feature = "dev-tools"))]
use ratatui::backend::TestBackend;
#[cfg(any(test, feature = "dev-tools"))]
use ratatui::buffer::Buffer;
#[cfg(any(test, feature = "dev-tools"))]
use ratatui::layout::Rect;
use ratatui::layout::Size;
use ratatui::{Frame, Terminal};
#[cfg(any(test, feature = "dev-tools"))]
use unicode_width::UnicodeWidthStr;

pub trait TerminalSurface {
    fn size(&self) -> io::Result<Size>;
    fn draw<F>(&mut self, render: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>);
}

pub struct InteractiveTerminal {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
}

impl InteractiveTerminal {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = match Terminal::new(backend) {
            Ok(t) => t,
            Err(err) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, LeaveAlternateScreen);
                let _ = disable_raw_mode();
                return Err(err);
            }
        };
        if let Err(err) = terminal.clear() {
            let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self {
            terminal,
            active: true,
        })
    }

    pub fn restore(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let leave = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let raw = disable_raw_mode();
        let cursor = self.terminal.show_cursor();
        leave.and(raw).and(cursor)
    }
}

impl Drop for InteractiveTerminal {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

impl TerminalSurface for InteractiveTerminal {
    fn size(&self) -> io::Result<Size> {
        self.terminal.size()
    }

    fn draw<F>(&mut self, render: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        self.terminal.draw(render)?;
        Ok(())
    }
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug)]
struct HeadlessShared {
    size: Size,
    last_screen: String,
}

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone)]
pub struct HeadlessTerminalHandle {
    shared: Arc<Mutex<HeadlessShared>>,
}

#[cfg(any(test, feature = "dev-tools"))]
impl HeadlessTerminalHandle {
    pub fn size(&self) -> Size {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size
    }

    #[cfg(test)]
    pub fn set_size(&self, width: u16, height: u16) {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size = Size::new(width.max(1), height.max(1));
    }

    pub fn screen_text(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_screen
            .clone()
    }
}

#[cfg(any(test, feature = "dev-tools"))]
pub struct HeadlessTerminal {
    terminal: Terminal<TestBackend>,
    shared: Arc<Mutex<HeadlessShared>>,
}

#[cfg(any(test, feature = "dev-tools"))]
impl HeadlessTerminal {
    pub fn new(width: u16, height: u16) -> io::Result<(Self, HeadlessTerminalHandle)> {
        let backend = TestBackend::new(width.max(1), height.max(1));
        let terminal = match Terminal::new(backend) {
            Ok(terminal) => terminal,
            Err(e) => match e {},
        };
        let initial_screen = render_buffer_to_string(terminal.backend().buffer());
        let shared = Arc::new(Mutex::new(HeadlessShared {
            size: Size::new(width.max(1), height.max(1)),
            last_screen: initial_screen,
        }));
        let handle = HeadlessTerminalHandle {
            shared: Arc::clone(&shared),
        };
        Ok((Self { terminal, shared }, handle))
    }

    fn apply_resize(&mut self, target: Size) -> io::Result<()> {
        let current = match self.terminal.size() {
            Ok(size) => size,
            Err(e) => match e {},
        };
        if current != target {
            self.terminal
                .backend_mut()
                .resize(target.width, target.height);
            match self
                .terminal
                .resize(Rect::new(0, 0, target.width, target.height))
            {
                Ok(()) => {}
                Err(e) => match e {},
            }
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "dev-tools"))]
impl TerminalSurface for HeadlessTerminal {
    fn size(&self) -> io::Result<Size> {
        Ok(self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .size)
    }

    fn draw<F>(&mut self, render: F) -> io::Result<()>
    where
        F: FnOnce(&mut Frame<'_>),
    {
        let target = self.size()?;
        self.apply_resize(target)?;
        match self.terminal.draw(render) {
            Ok(_) => {}
            Err(e) => match e {},
        }
        let screen = render_buffer_to_string(self.terminal.backend().buffer());
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_screen = screen;
        Ok(())
    }
}

#[cfg(any(test, feature = "dev-tools"))]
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
