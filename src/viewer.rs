use std::sync::Arc;

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::command::{
    Action, BoundCommand, CommandId, PaletteKind, PaletteOpenOptions, PanAmount, PanDirection,
};
use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::hints::{Hint, HintInput, HintSession};
use crate::history::{JumpHistory, LinkLabel, NavCause};
use crate::keymap::{
    KeyContext, KeyResolution, Keymap, SequenceResolver, ShortcutKey, SurfaceMode,
    normalize_key_event,
};
use crate::outline::OutlineCache;
use crate::palette::{
    InputHistory, PaletteReadView, PaletteSession, PaletteSubmitEffect, PaletteView,
};
use crate::pdf::{DocEpoch, PdfDocument};
use crate::search::{Search, SearchEvent, SearchNotice, SearchState};
use crate::viewport::{PageIndex, PanOffset, ViewportState, next_zoom_step, prev_zoom_step};

#[cfg(any(test, feature = "dev-tools"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Links,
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
    SearchProgress,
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
    Links(HintSession),
    None,
    Help { scroll: usize },
    Palette(Box<PaletteSession>),
}

#[derive(Debug)]
pub enum LinkEffect {
    Show(Option<ShortcutKey>),
    ReadLabel {
        page: PageIndex,
        rect: crate::pdf::PdfRect,
        label: LinkLabel,
    },
    Open(String),
}
#[derive(Debug, Default)]
pub struct ViewerEffects {
    pub link: Option<LinkEffect>,
    pub redraw: bool,
    pub reload_document: bool,
    pub quit: bool,
}

impl ViewerEffects {
    pub const NONE: Self = Self {
        link: None,
        redraw: false,
        reload_document: false,
        quit: false,
    };
    pub const REDRAW: Self = Self {
        link: None,
        redraw: true,
        reload_document: false,
        quit: false,
    };
    pub const RELOAD: Self = Self {
        link: None,
        redraw: false,
        reload_document: true,
        quit: false,
    };
    pub const QUIT: Self = Self {
        link: None,
        redraw: false,
        reload_document: false,
        quit: true,
    };

    const fn redraw_if(changed: bool) -> Self {
        if changed { Self::REDRAW } else { Self::NONE }
    }

    fn merge(&mut self, other: Self) {
        self.redraw |= other.redraw;
        self.reload_document |= other.reload_document;
        self.quit |= other.quit;
        if other.link.is_some() {
            self.link = other.link;
        }
    }
}

pub struct Viewer {
    pub doc: Arc<PdfDocument>,
    pub viewport: ViewportState,
    pub overlay: Overlay,
    search: Search,
    search_prewarmed_epoch: Option<DocEpoch>,
    pub history: JumpHistory,
    pub pending_labels: usize,
    pub outline: OutlineCache,
    pub notice: Option<Notice>,
    pub input_history: InputHistory,
    pub view_revision: u64,
    pub palette_data_revision: u64,
}

impl Viewer {
    pub fn new(doc: Arc<PdfDocument>, config: &AppConfig, search: Search) -> Self {
        let viewport = ViewportState::new(
            config.initial_page,
            config.initial_layout,
            config.spread_direction,
            config.spread_cover,
            config.initial_zoom,
            doc.page_count(),
        );

        Self {
            doc,
            viewport,
            overlay: Overlay::None,
            search,
            search_prewarmed_epoch: None,
            history: JumpHistory::default(),
            pending_labels: 0,
            outline: OutlineCache::default(),
            notice: None,
            input_history: InputHistory::default(),
            view_revision: 1,
            palette_data_revision: 1,
        }
    }

    pub fn search_state(&self) -> &SearchState {
        self.search.state()
    }

    pub fn ensure_search_prewarmed(&mut self) {
        let epoch = self.doc.epoch();
        if self.search_prewarmed_epoch != Some(epoch) {
            self.search_prewarmed_epoch = Some(epoch);
            self.search.prewarm(Arc::clone(&self.doc));
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn mode(&self) -> Mode {
        match &self.overlay {
            Overlay::Links(_) => Mode::Links,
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
            Overlay::Links(_) => (SurfaceMode::Links, true),
            Overlay::None => (SurfaceMode::Normal, true),
            Overlay::Help { .. } => (SurfaceMode::Help, true),
            Overlay::Palette(session) => {
                (SurfaceMode::Palette(session.kind()), session.input_empty())
            }
        };
        KeyContext {
            surface,
            search_active: self.search_state().is_active(),
            palette_input_empty,
        }
    }

    pub fn palette_view(&self) -> Option<PaletteView<'_>> {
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
            .or_else(|| self.search_state().status_bar_segment())
    }

    pub fn set_notice(&mut self, kind: NoticeKind, level: NoticeLevel, message: impl Into<String>) {
        self.notice = Some(Notice {
            kind,
            level,
            message: message.into(),
        });
    }

    pub fn clear_notice(&mut self) -> bool {
        self.notice.take().is_some()
    }

    fn clear_render_notices(&mut self) -> bool {
        if self
            .notice
            .as_ref()
            .is_some_and(|n| matches!(n.kind, NoticeKind::RenderError { .. }))
        {
            self.notice = None;
            return true;
        }
        false
    }

    pub fn reconcile_render(
        &mut self,
        effective_pan: PanOffset,
        all_ready: bool,
        failure: Option<(DocEpoch, PageIndex, &str)>,
    ) -> bool {
        // Always persist clamped pan back into ViewportState so overshoot never accumulates.
        self.viewport.reconcile_pan(effective_pan);
        if let Some((epoch, page, msg)) = failure {
            if self.notice.is_none() {
                self.set_notice(
                    NoticeKind::RenderError { epoch, page },
                    NoticeLevel::Error,
                    format!("Could not render page {}: {msg}", page.display()),
                );
                return true;
            }
            false
        } else if all_ready {
            self.clear_render_notices()
        } else {
            false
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

    fn clear_search_progress_notice(&mut self) -> bool {
        if self
            .notice
            .as_ref()
            .is_some_and(|n| matches!(n.kind, NoticeKind::SearchProgress))
        {
            self.notice = None;
            return true;
        }
        false
    }

    fn read_view<'a>(&'a self, keymap: &'a Keymap) -> PaletteReadView<'a> {
        PaletteReadView {
            page_count: self.doc.page_count(),
            viewport: &self.viewport,
            search: self.search_state(),
            history: &self.history,
            outline: &self.outline,
            keymap,
        }
    }

    fn with_palette_mut<R>(
        &mut self,
        keymap: &Keymap,
        f: impl FnOnce(&mut PaletteSession, &PaletteReadView<'_>) -> R,
    ) -> Option<R> {
        let Overlay::Palette(session) = &mut self.overlay else {
            return None;
        };
        let read_view = PaletteReadView {
            page_count: self.doc.page_count(),
            viewport: &self.viewport,
            search: self.search.state(),
            history: &self.history,
            outline: &self.outline,
            keymap,
        };
        Some(f(session, &read_view))
    }

    pub fn sync_overlay(&mut self, keymap: &Keymap) -> bool {
        if let Overlay::Palette(session) = &self.overlay
            && session.kind() == PaletteKind::Outline
        {
            let _ = self.outline.ensure_loaded(&self.doc);
        }
        let rev = self.palette_data_revision;
        self.with_palette_mut(keymap, |session, read_view| {
            session.sync_if_stale(read_view, rev)
        })
        .unwrap_or(false)
    }

    pub fn cancel_hints(&mut self) {
        if matches!(self.overlay, Overlay::Links(_)) {
            self.overlay = Overlay::None;
        }
    }
    pub fn show_hints(
        &mut self,
        slots: &crate::render::scene::SlotList,
        trigger: Option<ShortcutKey>,
    ) {
        match HintSession::new(&self.doc, slots, trigger) {
            Ok(hints) => self.overlay = Overlay::Links(hints),
            Err(message) => {
                self.set_notice(NoticeKind::CommandFeedback, NoticeLevel::Warning, message)
            }
        }
    }

    fn follow_hint(&mut self, hint: Hint) -> ViewerEffects {
        self.overlay = Overlay::None;
        let link = match hint.target {
            crate::pdf::LinkTarget::Page(page) => {
                let text = LinkLabel::default();
                if !self.navigate_to(PageIndex(page), NavCause::Link { text: text.clone() }) {
                    return ViewerEffects::REDRAW;
                }
                LinkEffect::ReadLabel {
                    page: hint.page,
                    rect: hint.annotation,
                    label: text,
                }
            }
            crate::pdf::LinkTarget::Url(url) => LinkEffect::Open(url),
        };
        ViewerEffects {
            link: Some(link),
            ..ViewerEffects::REDRAW
        }
    }

    pub fn dispatch_key_command(
        &mut self,
        cmd: BoundCommand,
        trigger: Option<ShortcutKey>,
        resolver: &mut SequenceResolver,
        viewer_area: Rect,
    ) -> ViewerEffects {
        let mut effects = self.apply(Action::Command(cmd), resolver.keymap(), viewer_area);
        if let Some(LinkEffect::Show(key)) = &mut effects.link {
            *key = trigger;
        }
        resolver.reconcile(&self.key_context());
        effects
    }

    pub fn handle_key_event(
        &mut self,
        key: KeyEvent,
        resolver: &mut SequenceResolver,
        viewer_area: Rect,
    ) -> ViewerEffects {
        let ctx = self.key_context();
        let had_pending = resolver.has_pending();
        let mut effects = match resolver.handle_key(key, &ctx) {
            KeyResolution::Dispatch(cmd) => {
                self.dispatch_key_command(cmd, normalize_key_event(key), resolver, viewer_area)
            }
            KeyResolution::Pending | KeyResolution::Cleared => ViewerEffects::REDRAW,
            KeyResolution::Unbound(raw_key) => self.handle_unbound_key(raw_key, resolver.keymap()),
        };
        effects.redraw |= had_pending;
        effects
    }

    fn handle_unbound_key(&mut self, raw_key: KeyEvent, keymap: &Keymap) -> ViewerEffects {
        match &mut self.overlay {
            Overlay::None | Overlay::Help { .. } => ViewerEffects::NONE,
            Overlay::Links(session) => match session.handle_key(raw_key) {
                HintInput::Ignored => ViewerEffects::NONE,
                HintInput::Narrowed => ViewerEffects::REDRAW,
                HintInput::Cancelled => {
                    self.cancel_hints();
                    ViewerEffects::REDRAW
                }
                HintInput::Selected(hint) => self.follow_hint(hint),
            },
            Overlay::Palette(_) => {
                let changed = self
                    .with_palette_mut(keymap, |session, read_view| {
                        session.handle_text_key(raw_key, read_view)
                    })
                    .unwrap_or(false);
                if changed {
                    self.clear_notice();
                }
                ViewerEffects::redraw_if(changed)
            }
        }
    }

    pub fn handle_search_event(&mut self, event: SearchEvent, keymap: &Keymap) -> bool {
        let (changed, notice) = self.search.handle_event(event);
        let cleared_progress = if !self.search_state().is_in_progress()
            || !self.search_state().palette_entries().is_empty()
        {
            self.clear_search_progress_notice()
        } else {
            false
        };
        match notice {
            SearchNotice::None => {}
            SearchNotice::Searching => {
                self.set_notice(
                    NoticeKind::SearchProgress,
                    NoticeLevel::Warning,
                    "searching...",
                );
            }
            SearchNotice::HighlightUnavailable => {
                self.set_notice(
                    NoticeKind::SearchWarning,
                    NoticeLevel::Warning,
                    "some search highlights are unavailable",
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
        changed || cleared_progress
    }

    pub fn on_document_reloaded(&mut self, new_doc: Arc<PdfDocument>, keymap: &Keymap) {
        let old_epoch = self.doc.epoch();
        let old_page_count = self.doc.page_count();
        self.cancel_hints();
        self.doc = Arc::clone(&new_doc);
        self.viewport
            .reconcile_page_count(old_page_count, self.doc.page_count());
        self.history.clear();
        self.outline.clear();
        self.clear_notice();
        self.search.on_document_reloaded(old_epoch, new_doc);
        self.view_revision += 1;
        self.palette_data_revision += 1;
        self.sync_overlay(keymap);
    }

    pub fn apply(&mut self, action: Action, keymap: &Keymap, viewer_area: Rect) -> ViewerEffects {
        let mut effects = ViewerEffects::NONE;
        let mut next = Some(action);

        while let Some(current) = next.take() {
            match self.apply_single(current, keymap, viewer_area) {
                Ok((step_effects, follow_up)) => {
                    effects.merge(step_effects);
                    next = follow_up;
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
                    effects.redraw = true;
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
    ) -> AppResult<(ViewerEffects, Option<Action>)> {
        match action {
            Action::SubmitSearch { query, matcher } => {
                self.clear_notice();
                self.search.submit(Arc::clone(&self.doc), query, matcher);
                self.palette_data_revision += 1;
                Ok((ViewerEffects::REDRAW, None))
            }
            Action::JumpSearchResult { page } => {
                let cleared = self.clear_notice();
                let selected_changed = self.search.select_page(page);
                let query = self.search_state().query().to_string();
                let changed = self.navigate_to(page, NavCause::Search { query });
                Ok((
                    ViewerEffects::redraw_if(changed || selected_changed || cleared),
                    None,
                ))
            }
            Action::JumpHistory { entry_id } => {
                let cleared = self.clear_notice();
                let changed = self
                    .history
                    .jump_to(self.viewport.page(), entry_id)
                    .is_some_and(|target| self.navigate_to(target, NavCause::HistoryMove));
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            Action::JumpOutline { page, title } => {
                let cleared = self.clear_notice();
                let changed = self.navigate_to(page, NavCause::Outline { title });
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            Action::Command(cmd) => self.apply_command(cmd, keymap, viewer_area),
        }
    }

    fn apply_zoom(&mut self, target: f32) -> ViewerEffects {
        let changed = self.viewport.set_zoom(target);
        if changed {
            self.view_revision += 1;
        }
        let cleared = self.clear_notice();
        ViewerEffects::redraw_if(changed || cleared)
    }

    fn apply_command(
        &mut self,
        cmd: BoundCommand,
        keymap: &Keymap,
        viewer_area: Rect,
    ) -> AppResult<(ViewerEffects, Option<Action>)> {
        if cmd.spec().requires_search && !self.search_state().is_active() {
            return Err(AppError::invalid_argument(format!(
                "{} requires an active search",
                cmd.spec().name
            )));
        }

        match cmd {
            BoundCommand::NextPage => {
                let target = self
                    .viewport
                    .next_page(self.viewport.page(), self.doc.page_count());
                let changed = self.navigate_to(target, NavCause::Step);
                let cleared = self.clear_notice();
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::PrevPage => {
                let target = self
                    .viewport
                    .prev_page(self.viewport.page(), self.doc.page_count());
                let changed = self.navigate_to(target, NavCause::Step);
                let cleared = self.clear_notice();
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::FirstPage => {
                let changed = self.navigate_to(PageIndex(0), NavCause::FirstPage);
                let cleared = self.clear_notice();
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::LastPage => {
                let last = PageIndex(self.doc.page_count().saturating_sub(1));
                let changed = self.navigate_to(last, NavCause::LastPage);
                let cleared = self.clear_notice();
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::GotoPage(page) => {
                let page_count = self.doc.page_count();
                if page.get() >= page_count {
                    return Err(AppError::page_out_of_range(page.display(), page_count));
                }
                let changed = self.navigate_to(page, NavCause::GotoPage);
                let cleared = self.clear_notice();
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::SetZoom(value) => {
                if !value.is_finite() || value <= 0.0 {
                    return Err(AppError::invalid_argument(
                        "zoom ratio must be a positive finite value",
                    ));
                }
                Ok((self.apply_zoom(value), None))
            }
            BoundCommand::ZoomIn => {
                Ok((self.apply_zoom(next_zoom_step(self.viewport.zoom())), None))
            }
            BoundCommand::ZoomOut => {
                Ok((self.apply_zoom(prev_zoom_step(self.viewport.zoom())), None))
            }
            BoundCommand::ZoomReset => Ok((self.apply_zoom(1.0), None)),
            BoundCommand::Pan { direction, amount } => {
                let cleared = self.clear_notice();
                let cells = match amount {
                    PanAmount::DefaultStep => {
                        let min_dim = viewer_area.width.min(viewer_area.height);
                        i32::from((min_dim / 5).max(1))
                    }
                    PanAmount::Cells(c) => c,
                };
                let (dx, dy) = match direction {
                    PanDirection::Left => (cells.saturating_neg(), 0),
                    PanDirection::Right => (cells, 0),
                    PanDirection::Up => (0, cells.saturating_neg()),
                    PanDirection::Down => (0, cells),
                };
                let panned = self.viewport.pan_by(dx, dy);
                if panned {
                    self.view_revision += 1;
                }
                Ok((ViewerEffects::redraw_if(panned || cleared), None))
            }
            BoundCommand::LayoutSingle => {
                let cleared = self.clear_notice();
                let changed = self.viewport.set_layout_single(self.doc.page_count());
                if changed {
                    self.view_revision += 1;
                    self.palette_data_revision += 1;
                }
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::LayoutSpread { direction, cover } => {
                let cleared = self.clear_notice();
                let changed =
                    self.viewport
                        .set_layout_spread(direction, cover, self.doc.page_count());
                if changed {
                    self.view_revision += 1;
                    self.palette_data_revision += 1;
                }
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::OpenPalette { kind, options } => {
                self.open_palette(kind, options, keymap)?;
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::ClosePalette => {
                self.overlay = Overlay::None;
                self.clear_notice();
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::PaletteSubmit => {
                let Overlay::Palette(session) = &self.overlay else {
                    return Ok((ViewerEffects::NONE, None));
                };
                let effect = session.submit(&self.read_view(keymap))?;
                match effect {
                    PaletteSubmitEffect::Close => {
                        self.overlay = Overlay::None;
                        self.clear_notice();
                        Ok((ViewerEffects::REDRAW, None))
                    }
                    PaletteSubmitEffect::Reopen { kind, options } => {
                        self.open_palette(kind, options, keymap)?;
                        Ok((ViewerEffects::REDRAW, None))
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
                        Ok((ViewerEffects::REDRAW, Some(action)))
                    }
                }
            }
            BoundCommand::PaletteComplete => {
                let changed = self
                    .with_palette_mut(keymap, |session, read_view| session.complete(read_view))
                    .unwrap_or(false);
                Ok((ViewerEffects::redraw_if(changed), None))
            }
            BoundCommand::PaletteSelectNext | BoundCommand::PaletteSelectPrev => {
                let forward = matches!(cmd, BoundCommand::PaletteSelectNext);
                let changed = self
                    .with_palette_mut(keymap, |session, read_view| {
                        if forward {
                            session.select_next(read_view)
                        } else {
                            session.select_prev(read_view)
                        }
                    })
                    .unwrap_or(false);
                Ok((ViewerEffects::redraw_if(changed), None))
            }
            BoundCommand::PaletteInputHistoryOlder | BoundCommand::PaletteInputHistoryNewer => {
                let older = matches!(cmd, BoundCommand::PaletteInputHistoryOlder);
                let changed = self
                    .with_palette_mut(keymap, |session, read_view| {
                        session.recall_history(older, read_view)
                    })
                    .unwrap_or(false);
                Ok((ViewerEffects::redraw_if(changed), None))
            }
            BoundCommand::OpenHelp => {
                // Replacing `overlay` atomically guarantees Help and Palette never coexist.
                self.overlay = Overlay::Help { scroll: 0 };
                self.clear_notice();
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::CloseHelp => {
                self.overlay = Overlay::None;
                self.clear_notice();
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::HelpScrollDown => {
                if let Overlay::Help { scroll } = &mut self.overlay {
                    *scroll = scroll.saturating_add(1);
                    return Ok((ViewerEffects::REDRAW, None));
                }
                Ok((ViewerEffects::NONE, None))
            }
            BoundCommand::HelpScrollUp => {
                if let Overlay::Help { scroll } = &mut self.overlay {
                    *scroll = scroll.saturating_sub(1);
                    return Ok((ViewerEffects::REDRAW, None));
                }
                Ok((ViewerEffects::NONE, None))
            }
            BoundCommand::OpenSearch => {
                let initial_input = self.search_state().query().to_string();
                let initial_matcher = Some(self.search_state().matcher());
                self.open_palette(
                    PaletteKind::Search,
                    PaletteOpenOptions {
                        initial_input,
                        initial_matcher,
                    },
                    keymap,
                )?;
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::OpenSearchResults => {
                self.open_palette(
                    PaletteKind::SearchResults,
                    PaletteOpenOptions::default(),
                    keymap,
                )?;
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::NextSearchHit | BoundCommand::PrevSearchHit => {
                let forward = matches!(cmd, BoundCommand::NextSearchHit);
                let visible = self.viewport.visible_pages(self.doc.page_count());
                match self.search.step_hit(forward, visible) {
                    Ok(page) => {
                        let query = self.search_state().query().to_string();
                        self.navigate_to(page, NavCause::Search { query });
                        self.clear_notice();
                        Ok((ViewerEffects::REDRAW, None))
                    }
                    Err(SearchNotice::Searching) => {
                        self.set_notice(
                            NoticeKind::SearchProgress,
                            NoticeLevel::Warning,
                            "searching...",
                        );
                        Ok((ViewerEffects::REDRAW, None))
                    }
                    Err(_) => {
                        let cleared = self.clear_search_progress_notice();
                        Ok((ViewerEffects::redraw_if(cleared), None))
                    }
                }
            }
            BoundCommand::CancelSearch => {
                let canceled = self.search.cancel();
                let cleared = self.clear_notice();
                self.palette_data_revision += 1;
                Ok((ViewerEffects::redraw_if(canceled || cleared), None))
            }
            BoundCommand::HistoryBack => {
                let cleared = self.clear_notice();
                let Some(target) = self.history.back(self.viewport.page()) else {
                    return Ok((ViewerEffects::redraw_if(cleared), None));
                };
                let changed = self.navigate_to(target, NavCause::HistoryMove);
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::HistoryForward => {
                let cleared = self.clear_notice();
                let Some(target) = self.history.forward(self.viewport.page()) else {
                    return Ok((ViewerEffects::redraw_if(cleared), None));
                };
                let changed = self.navigate_to(target, NavCause::HistoryMove);
                Ok((ViewerEffects::redraw_if(changed || cleared), None))
            }
            BoundCommand::OpenHistory => {
                self.open_palette(PaletteKind::History, PaletteOpenOptions::default(), keymap)?;
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::LinkHints => {
                self.clear_notice();
                self.overlay = Overlay::None;
                Ok((
                    ViewerEffects {
                        link: Some(LinkEffect::Show(None)),
                        ..ViewerEffects::REDRAW
                    },
                    None,
                ))
            }
            BoundCommand::OpenOutline => {
                self.open_palette(PaletteKind::Outline, PaletteOpenOptions::default(), keymap)?;
                Ok((ViewerEffects::REDRAW, None))
            }
            BoundCommand::ReloadDocument => {
                if self.doc.path().is_none() {
                    return Err(AppError::unsupported(
                        "cannot reload a document read from stdin",
                    ));
                }
                Ok((ViewerEffects::RELOAD, None))
            }
            BoundCommand::Quit => Ok((ViewerEffects::QUIT, None)),
        }
    }

    fn open_palette(
        &mut self,
        kind: PaletteKind,
        options: PaletteOpenOptions,
        keymap: &Keymap,
    ) -> AppResult<()> {
        if kind == PaletteKind::SearchResults && !self.search_state().is_active() {
            return Err(AppError::invalid_argument(format!(
                "{} requires an active search",
                CommandId::OpenSearchResults.spec().name
            )));
        }
        if kind == PaletteKind::Outline {
            self.outline.ensure_loaded(&self.doc)?;
        }
        let history_entries = self.input_history.snapshot_for(kind);
        let read_view = self.read_view(keymap);
        let session = PaletteSession::open(
            kind,
            options,
            history_entries,
            &read_view,
            self.palette_data_revision,
        );
        self.overlay = Overlay::Palette(Box::new(session));
        self.clear_notice();
        Ok(())
    }

    fn navigate_to(&mut self, raw_target: PageIndex, cause: NavCause) -> bool {
        let from = self.viewport.page();
        let changed = self.viewport.set_page(raw_target, self.doc.page_count());
        self.history
            .record_navigation(from, self.viewport.page(), cause.clone());
        self.palette_data_revision += 1;
        if !changed {
            return false;
        }
        if !matches!(cause, NavCause::Search { .. }) {
            self.search.clear_current_hit();
        }
        self.clear_render_notices();
        self.view_revision += 1;
        true
    }
}
