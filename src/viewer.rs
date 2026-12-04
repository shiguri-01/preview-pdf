use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::command::{
    Action, BoundCommand, CommandId, PaletteKind, PaletteOpenOptions, PanAmount, PanDirection,
};
use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::history::{JumpHistory, NavCause};
use crate::keymap::{KeyContext, KeyResolution, Keymap, SequenceResolver, SurfaceMode};
use crate::outline::OutlineCache;
use crate::palette::{
    InputHistory, PaletteReadView, PaletteSession, PaletteSubmitEffect, PaletteView,
};
use crate::pdf::{DocEpoch, PdfDocument};
use crate::search::worker::SearchWorker;
use crate::search::{SearchEvent, SearchNotice, SearchState};
use crate::viewport::{
    LayoutMode, PageIndex, PanOffset, ViewportState, next_zoom_step, prev_zoom_step,
};

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Palette,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    RenderError { epoch: DocEpoch, page: PageIndex },
    ReloadError,
    SearchWarning,
    CommandFeedback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    pub level: NoticeLevel,
    pub message: String,
}

pub enum Overlay {
    None,
    Help { scroll: usize },
    Palette(Box<PaletteSession>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerEffect {
    Redraw,
    ReloadDocument,
    Quit,
}

pub struct Viewer {
    pub doc: Arc<PdfDocument>,
    pub viewport: ViewportState,
    pub overlay: Overlay,
    pub search: SearchState,
    pub history: JumpHistory,
    pub outline: OutlineCache,
    pub notice: Option<Notice>,
    pub input_history: InputHistory,
    pub view_revision: u64,
    pub palette_data_revision: u64,
}

impl Viewer {
    pub fn new(doc: Arc<PdfDocument>, config: &AppConfig) -> Self {
        let mut viewport = ViewportState {
            page: config.initial_page,
            layout: config.initial_layout,
            spread_direction: config.spread_direction,
            spread_cover: config.spread_cover,
            zoom: config.initial_zoom,
            pan: PanOffset::default(),
        };
        viewport.normalize_current_page(doc.page_count());

        Self {
            doc,
            viewport,
            overlay: Overlay::None,
            search: SearchState::default(),
            history: JumpHistory::default(),
            outline: OutlineCache::default(),
            notice: None,
            input_history: InputHistory::default(),
            view_revision: 1,
            palette_data_revision: 1,
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn mode(&self) -> Mode {
        match &self.overlay {
            Overlay::None => Mode::Normal,
            Overlay::Help { .. } => Mode::Help,
            Overlay::Palette(_) => Mode::Palette,
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn palette_open(&self) -> bool {
        matches!(self.overlay, Overlay::Palette(_))
    }

    pub fn key_context(&self) -> KeyContext {
        let (surface, palette_input_empty) = match &self.overlay {
            Overlay::None => (SurfaceMode::Normal, true),
            Overlay::Help { .. } => (SurfaceMode::Help, true),
            Overlay::Palette(session) => {
                (SurfaceMode::Palette(session.kind()), session.input_empty())
            }
        };
        KeyContext {
            surface,
            search_active: self.search.is_active(),
            palette_input_empty,
        }
    }

    pub fn palette_view(&self) -> Option<PaletteView> {
        match &self.overlay {
            Overlay::Palette(session) => Some(session.view()),
            _ => None,
        }
    }

    pub fn help_scroll(&self) -> Option<usize> {
        match &self.overlay {
            Overlay::Help { scroll } => Some(*scroll),
            _ => None,
        }
    }

    pub fn clamp_help_scroll(&mut self, max_scroll: usize) {
        if let Overlay::Help { scroll } = &mut self.overlay {
            *scroll = (*scroll).min(max_scroll);
        }
    }

    pub fn status_right_segment(&self, resolver: &SequenceResolver) -> Option<String> {
        resolver
            .pending_status()
            .or_else(|| self.search.status_bar_segment())
    }

    pub fn set_notice(&mut self, kind: NoticeKind, level: NoticeLevel, message: impl Into<String>) {
        self.notice = Some(Notice {
            kind,
            level,
            message: message.into(),
        });
    }

    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    pub fn clear_render_notices(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|n| matches!(n.kind, NoticeKind::RenderError { .. }))
        {
            self.notice = None;
        }
    }

    pub fn clear_reload_notices(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|n| matches!(n.kind, NoticeKind::ReloadError))
        {
            self.notice = None;
        }
    }

    pub fn sync_overlay(&mut self, keymap: &Keymap) -> bool {
        let Overlay::Palette(session) = &mut self.overlay else {
            return false;
        };
        if session.kind() == PaletteKind::Outline {
            let _ = self.outline.ensure_loaded(&self.doc);
        }
        let read_view = PaletteReadView {
            page_count: self.doc.page_count(),
            viewport: &self.viewport,
            search: &self.search,
            history: &self.history,
            outline: &self.outline,
            keymap,
        };
        session.sync_if_stale(&read_view, self.palette_data_revision)
    }

    pub fn handle_key_event(
        &mut self,
        key: KeyEvent,
        resolver: &mut SequenceResolver,
        viewer_area: Rect,
        search_worker: Option<&mut SearchWorker>,
    ) -> Vec<ViewerEffect> {
        let ctx = self.key_context();
        match resolver.handle_key(key, &ctx) {
            KeyResolution::Dispatch(cmd) => {
                let effects = self.apply(
                    Action::Command(cmd),
                    resolver.keymap(),
                    viewer_area,
                    search_worker,
                );
                let next_ctx = self.key_context();
                resolver.reconcile(&next_ctx);
                effects
            }
            KeyResolution::Pending | KeyResolution::Cleared => vec![ViewerEffect::Redraw],
            KeyResolution::Unbound(raw_key) => {
                let mut changed = false;
                if let Overlay::Palette(session) = &mut self.overlay {
                    let read_view = PaletteReadView {
                        page_count: self.doc.page_count(),
                        viewport: &self.viewport,
                        search: &self.search,
                        history: &self.history,
                        outline: &self.outline,
                        keymap: resolver.keymap(),
                    };
                    changed = session.handle_text_key(raw_key, &read_view);
                    if changed {
                        self.clear_notice();
                    }
                }
                if changed {
                    vec![ViewerEffect::Redraw]
                } else {
                    Vec::new()
                }
            }
        }
    }

    pub fn handle_search_event(&mut self, event: SearchEvent, keymap: &Keymap) -> bool {
        let (changed, notice) = self.search.handle_event(event);
        match notice {
            SearchNotice::None => {}
            SearchNotice::Searching => {
                self.set_notice(
                    NoticeKind::SearchWarning,
                    NoticeLevel::Warning,
                    "searching...",
                );
            }
            SearchNotice::HighlightUnavailable => {
                self.set_notice(
                    NoticeKind::SearchWarning,
                    NoticeLevel::Warning,
                    "search match found, but text highlight bounds are unavailable on this PDF",
                );
            }
            SearchNotice::PageSkipped => {
                self.set_notice(
                    NoticeKind::SearchWarning,
                    NoticeLevel::Warning,
                    "some pages could not be searched",
                );
            }
        }
        if changed {
            self.palette_data_revision += 1;
            self.sync_overlay(keymap);
        }
        changed
    }

    pub fn on_document_reloaded(
        &mut self,
        new_doc: Arc<PdfDocument>,
        keymap: &Keymap,
        search_worker: Option<&mut SearchWorker>,
    ) {
        let old_epoch = self.doc.epoch();
        self.doc = Arc::clone(&new_doc);
        self.viewport.normalize_current_page(self.doc.page_count());
        self.viewport.pan = PanOffset::default();
        self.history.clear();
        self.outline.clear();
        self.clear_notice();
        self.search
            .on_document_reloaded(search_worker, old_epoch, new_doc);
        self.view_revision += 1;
        self.palette_data_revision += 1;
        self.sync_overlay(keymap);
    }

    pub fn apply(
        &mut self,
        action: Action,
        keymap: &Keymap,
        viewer_area: Rect,
        mut search_worker: Option<&mut SearchWorker>,
    ) -> Vec<ViewerEffect> {
        let mut effects = Vec::new();
        let mut queue = vec![action];

        while let Some(current) = queue.pop() {
            match self.apply_single(current, keymap, viewer_area, search_worker.as_deref_mut()) {
                Ok((step_effects, follow_up)) => {
                    effects.extend(step_effects);
                    if let Some(next) = follow_up {
                        queue.push(next);
                    }
                }
                Err(err) => {
                    let level = match err {
                        AppError::InvalidArgument(_) | AppError::Unsupported(_) => {
                            NoticeLevel::Warning
                        }
                        _ => NoticeLevel::Error,
                    };
                    let message = match err {
                        AppError::InvalidArgument(msg) | AppError::Unsupported(msg) => msg,
                        other => other.to_string(),
                    };
                    self.set_notice(NoticeKind::CommandFeedback, level, message);
                    effects.push(ViewerEffect::Redraw);
                }
            }
        }

        effects
    }

    fn apply_single(
        &mut self,
        action: Action,
        keymap: &Keymap,
        viewer_area: Rect,
        search_worker: Option<&mut SearchWorker>,
    ) -> AppResult<(Vec<ViewerEffect>, Option<Action>)> {
        match action {
            Action::SubmitSearch { query, matcher } => {
                self.clear_notice();
                self.search
                    .submit(search_worker, Arc::clone(&self.doc), query, matcher);
                self.palette_data_revision += 1;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            Action::JumpSearchResult { page } => {
                self.clear_notice();
                self.search.select_page(page);
                let query = self.search.query().to_string();
                let changed = self.navigate_to(page, NavCause::Search { query });
                Ok((
                    if changed {
                        vec![ViewerEffect::Redraw]
                    } else {
                        Vec::new()
                    },
                    None,
                ))
            }
            Action::JumpHistory { entry_id } => {
                self.clear_notice();
                if let Some(target) = self.history.jump_to(self.viewport.page, entry_id) {
                    let changed = self.navigate_to(target, NavCause::HistoryMove);
                    return Ok((
                        if changed {
                            vec![ViewerEffect::Redraw]
                        } else {
                            Vec::new()
                        },
                        None,
                    ));
                }
                Ok((Vec::new(), None))
            }
            Action::JumpOutline { page, title } => {
                self.clear_notice();
                let changed = self.navigate_to(page, NavCause::Outline { title });
                Ok((
                    if changed {
                        vec![ViewerEffect::Redraw]
                    } else {
                        Vec::new()
                    },
                    None,
                ))
            }
            Action::Command(cmd) => self.apply_command(cmd, keymap, viewer_area, search_worker),
        }
    }

    fn apply_command(
        &mut self,
        cmd: BoundCommand,
        keymap: &Keymap,
        viewer_area: Rect,
        search_worker: Option<&mut SearchWorker>,
    ) -> AppResult<(Vec<ViewerEffect>, Option<Action>)> {
        if cmd.spec().requires_search && !self.search.is_active() {
            return Err(AppError::invalid_argument(format!(
                "{} requires an active search",
                cmd.spec().name
            )));
        }

        match cmd {
            BoundCommand::NextPage => {
                let target = self
                    .viewport
                    .next_page(self.viewport.page, self.doc.page_count());
                let changed = self.navigate_to(target, NavCause::Step);
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::PrevPage => {
                let target = self
                    .viewport
                    .prev_page(self.viewport.page, self.doc.page_count());
                let changed = self.navigate_to(target, NavCause::Step);
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::FirstPage => {
                let changed = self.navigate_to(PageIndex(0), NavCause::FirstPage);
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::LastPage => {
                let last = PageIndex(self.doc.page_count().saturating_sub(1));
                let changed = self.navigate_to(last, NavCause::LastPage);
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::GotoPage(page) => {
                let page_count = self.doc.page_count();
                if page.get() >= page_count {
                    return Err(AppError::page_out_of_range(page.display(), page_count));
                }
                let changed = self.navigate_to(page, NavCause::GotoPage);
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::SetZoom(value) => {
                if !value.is_finite() || value <= 0.0 {
                    return Err(AppError::invalid_argument(
                        "zoom ratio must be a positive finite value",
                    ));
                }
                let changed = self.viewport.set_zoom(value);
                if changed {
                    self.view_revision += 1;
                }
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::ZoomIn => {
                let next = next_zoom_step(self.viewport.zoom);
                let changed = self.viewport.set_zoom(next);
                if changed {
                    self.view_revision += 1;
                }
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::ZoomOut => {
                let prev = prev_zoom_step(self.viewport.zoom);
                let changed = self.viewport.set_zoom(prev);
                if changed {
                    self.view_revision += 1;
                }
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::ZoomReset => {
                let changed = self.viewport.set_zoom(1.0);
                if changed {
                    self.view_revision += 1;
                }
                self.clear_notice();
                Ok((redraw_if(changed), None))
            }
            BoundCommand::Pan { direction, amount } => {
                self.clear_notice();
                if self.viewport.zoom <= 1.0 {
                    self.viewport.pan = PanOffset::default();
                    return Ok((Vec::new(), None));
                }
                let cells = match amount {
                    PanAmount::DefaultStep => {
                        let min_dim = viewer_area.width.min(viewer_area.height);
                        i32::from((min_dim / 5).max(1))
                    }
                    PanAmount::Cells(c) => c,
                };
                match direction {
                    PanDirection::Left => {
                        self.viewport.pan.cells_x = self.viewport.pan.cells_x.saturating_sub(cells);
                    }
                    PanDirection::Right => {
                        self.viewport.pan.cells_x = self.viewport.pan.cells_x.saturating_add(cells);
                    }
                    PanDirection::Up => {
                        self.viewport.pan.cells_y = self.viewport.pan.cells_y.saturating_sub(cells);
                    }
                    PanDirection::Down => {
                        self.viewport.pan.cells_y = self.viewport.pan.cells_y.saturating_add(cells);
                    }
                }
                self.view_revision += 1;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::LayoutSingle => {
                self.clear_notice();
                let changed = self.viewport.layout != LayoutMode::Single;
                self.viewport.layout = LayoutMode::Single;
                self.viewport.normalize_current_page(self.doc.page_count());
                if changed {
                    self.view_revision += 1;
                    self.palette_data_revision += 1;
                }
                Ok((redraw_if(changed), None))
            }
            BoundCommand::LayoutSpread { direction, cover } => {
                self.clear_notice();
                let prev = (
                    self.viewport.layout,
                    self.viewport.spread_direction,
                    self.viewport.spread_cover,
                    self.viewport.page,
                );
                self.viewport.layout = LayoutMode::Spread;
                if let Some(dir) = direction {
                    self.viewport.spread_direction = dir;
                }
                if let Some(cov) = cover {
                    self.viewport.spread_cover = cov;
                }
                self.viewport.normalize_current_page(self.doc.page_count());
                let changed = prev
                    != (
                        self.viewport.layout,
                        self.viewport.spread_direction,
                        self.viewport.spread_cover,
                        self.viewport.page,
                    );
                if changed {
                    self.view_revision += 1;
                    self.palette_data_revision += 1;
                }
                Ok((redraw_if(changed), None))
            }
            BoundCommand::OpenPalette { kind, options } => {
                self.open_palette(kind, options, keymap)?;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::ClosePalette => {
                self.overlay = Overlay::None;
                self.clear_notice();
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::PaletteSubmit => {
                let Overlay::Palette(session) = &self.overlay else {
                    return Ok((Vec::new(), None));
                };
                let read_view = PaletteReadView {
                    page_count: self.doc.page_count(),
                    viewport: &self.viewport,
                    search: &self.search,
                    history: &self.history,
                    outline: &self.outline,
                    keymap,
                };
                let effect = session.submit(&read_view)?;
                match effect {
                    PaletteSubmitEffect::Close => {
                        self.overlay = Overlay::None;
                        self.clear_notice();
                        Ok((vec![ViewerEffect::Redraw], None))
                    }
                    PaletteSubmitEffect::Reopen { kind, options } => {
                        self.open_palette(kind, options, keymap)?;
                        Ok((vec![ViewerEffect::Redraw], None))
                    }
                    PaletteSubmitEffect::Dispatch {
                        action,
                        history_record,
                    } => {
                        if let Some(rec) = history_record {
                            self.input_history.record(rec);
                        }
                        self.overlay = Overlay::None;
                        self.clear_notice();
                        Ok((vec![ViewerEffect::Redraw], Some(action)))
                    }
                }
            }
            BoundCommand::PaletteComplete => {
                let Overlay::Palette(session) = &mut self.overlay else {
                    return Ok((Vec::new(), None));
                };
                let read_view = PaletteReadView {
                    page_count: self.doc.page_count(),
                    viewport: &self.viewport,
                    search: &self.search,
                    history: &self.history,
                    outline: &self.outline,
                    keymap,
                };
                let changed = session.complete(&read_view);
                Ok((redraw_if(changed), None))
            }
            BoundCommand::PaletteSelectNext | BoundCommand::PaletteSelectPrev => {
                let forward = matches!(cmd, BoundCommand::PaletteSelectNext);
                let Overlay::Palette(session) = &mut self.overlay else {
                    return Ok((Vec::new(), None));
                };
                let read_view = PaletteReadView {
                    page_count: self.doc.page_count(),
                    viewport: &self.viewport,
                    search: &self.search,
                    history: &self.history,
                    outline: &self.outline,
                    keymap,
                };
                let changed = if forward {
                    session.select_next(&read_view)
                } else {
                    session.select_prev(&read_view)
                };
                Ok((redraw_if(changed), None))
            }
            BoundCommand::PaletteInputHistoryOlder | BoundCommand::PaletteInputHistoryNewer => {
                let older = matches!(cmd, BoundCommand::PaletteInputHistoryOlder);
                let Overlay::Palette(session) = &mut self.overlay else {
                    return Ok((Vec::new(), None));
                };
                let read_view = PaletteReadView {
                    page_count: self.doc.page_count(),
                    viewport: &self.viewport,
                    search: &self.search,
                    history: &self.history,
                    outline: &self.outline,
                    keymap,
                };
                let changed = session.recall_history(older, &read_view);
                Ok((redraw_if(changed), None))
            }
            BoundCommand::OpenHelp => {
                // Replacing `overlay` atomically guarantees Help and Palette never coexist.
                self.overlay = Overlay::Help { scroll: 0 };
                self.clear_notice();
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::CloseHelp => {
                self.overlay = Overlay::None;
                self.clear_notice();
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::HelpScrollDown => {
                if let Overlay::Help { scroll } = &mut self.overlay {
                    *scroll = scroll.saturating_add(1);
                    return Ok((vec![ViewerEffect::Redraw], None));
                }
                Ok((Vec::new(), None))
            }
            BoundCommand::HelpScrollUp => {
                if let Overlay::Help { scroll } = &mut self.overlay {
                    *scroll = scroll.saturating_sub(1);
                    return Ok((vec![ViewerEffect::Redraw], None));
                }
                Ok((Vec::new(), None))
            }
            BoundCommand::OpenSearch => {
                let initial_input = self.search.query().to_string();
                let initial_selection_id = Some(self.search.matcher().as_str().to_string());
                self.open_palette(
                    PaletteKind::Search,
                    PaletteOpenOptions {
                        initial_input,
                        initial_selection_id,
                    },
                    keymap,
                )?;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::OpenSearchResults => {
                self.open_palette(
                    PaletteKind::SearchResults,
                    PaletteOpenOptions::default(),
                    keymap,
                )?;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::NextSearchHit | BoundCommand::PrevSearchHit => {
                let forward = matches!(cmd, BoundCommand::NextSearchHit);
                match self.search.step_hit(forward) {
                    Ok(page) => {
                        let query = self.search.query().to_string();
                        self.navigate_to(page, NavCause::Search { query });
                        self.clear_notice();
                        Ok((vec![ViewerEffect::Redraw], None))
                    }
                    Err(SearchNotice::Searching) => {
                        self.set_notice(
                            NoticeKind::SearchWarning,
                            NoticeLevel::Warning,
                            "searching...",
                        );
                        Ok((vec![ViewerEffect::Redraw], None))
                    }
                    Err(_) => Ok((Vec::new(), None)),
                }
            }
            BoundCommand::CancelSearch => {
                let canceled = self.search.cancel(search_worker);
                self.clear_notice();
                self.palette_data_revision += 1;
                Ok((redraw_if(canceled), None))
            }
            BoundCommand::HistoryBack => {
                self.clear_notice();
                let Some(target) = self.history.back(self.viewport.page) else {
                    return Ok((Vec::new(), None));
                };
                let changed = self.navigate_to(target, NavCause::HistoryMove);
                self.palette_data_revision += 1;
                Ok((redraw_if(changed), None))
            }
            BoundCommand::HistoryForward => {
                self.clear_notice();
                let Some(target) = self.history.forward(self.viewport.page) else {
                    return Ok((Vec::new(), None));
                };
                let changed = self.navigate_to(target, NavCause::HistoryMove);
                self.palette_data_revision += 1;
                Ok((redraw_if(changed), None))
            }
            BoundCommand::OpenHistory => {
                self.open_palette(PaletteKind::History, PaletteOpenOptions::default(), keymap)?;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::OpenOutline => {
                self.outline.ensure_loaded(&self.doc)?;
                self.open_palette(PaletteKind::Outline, PaletteOpenOptions::default(), keymap)?;
                Ok((vec![ViewerEffect::Redraw], None))
            }
            BoundCommand::ReloadDocument => Ok((vec![ViewerEffect::ReloadDocument], None)),
            BoundCommand::Quit => Ok((vec![ViewerEffect::Quit], None)),
        }
    }

    fn open_palette(
        &mut self,
        kind: PaletteKind,
        options: PaletteOpenOptions,
        keymap: &Keymap,
    ) -> AppResult<()> {
        if kind == PaletteKind::SearchResults && !self.search.is_active() {
            return Err(AppError::invalid_argument(format!(
                "{} requires an active search",
                CommandId::OpenSearchResults.spec().name
            )));
        }
        if kind == PaletteKind::Outline {
            self.outline.ensure_loaded(&self.doc)?;
        }
        let history_entries = self.input_history.snapshot_for(kind);
        let read_view = PaletteReadView {
            page_count: self.doc.page_count(),
            viewport: &self.viewport,
            search: &self.search,
            history: &self.history,
            outline: &self.outline,
            keymap,
        };
        let session = PaletteSession::open(
            kind,
            options,
            history_entries,
            &read_view,
            self.palette_data_revision,
        )?;
        self.overlay = Overlay::Palette(Box::new(session));
        self.clear_notice();
        Ok(())
    }

    fn navigate_to(&mut self, raw_target: PageIndex, cause: NavCause) -> bool {
        let from = self.viewport.page;
        let to = self
            .viewport
            .normalize_page(raw_target, self.doc.page_count());
        self.history.record_navigation(from, to, cause);
        self.palette_data_revision += 1;
        if from == to {
            return false;
        }
        self.viewport.page = to;
        self.viewport.pan = PanOffset::default();
        self.clear_render_notices();
        self.view_revision += 1;
        true
    }
}

fn redraw_if(changed: bool) -> Vec<ViewerEffect> {
    if changed {
        vec![ViewerEffect::Redraw]
    } else {
        Vec::new()
    }
}
